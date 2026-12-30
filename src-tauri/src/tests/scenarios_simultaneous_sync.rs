//! Scenario tests: two devices sync the same vault at the same moment (Use Case 2 — Cross-Device
//! Access).
//!
//! The list of files in the cloud is one file, so the device that sends it last replaces the other
//! one's. No file may get lost by that: whoever finds a list that it doesn't know must get a conflict,
//! and the pull that follows must bring its own files along.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use tauri::Manager as _;
use tauri::ipc::Channel;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

use super::scenarios_interrupted_key_upload::rotate;
use super::scenarios_key_change::set_up_test_recovery;
use super::scenarios_two_devices::{
    CloudWithEvent, Event, back_up, contents_of, create_vault_on_two_devices, restore,
};
use crate::auth::ceremonies::test_support::*;
use crate::auth::ceremonies::{
    Argon2MigrationIntent, RecoverWithPhraseRequest, VaultLocation, recover_with_phrase,
    unlock_vault,
};
use crate::auth::staging::staging_directory;
use crate::auth::{SessionManager, Tier};
use crate::crypto::{KeyEncryptionKey, VaultId};
use crate::storage::cloud::backup::blob_remote_path;
use crate::storage::cloud::folder_check::forget_seen_manifest;
use crate::storage::cloud::manifest_backup::upload_manifest_backup;
use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
use crate::storage::cloud::pull::pulled_database_path;
use crate::storage::cloud::sync::fetch_missing_file_blobs;
use crate::storage::cloud::{CloudTransport, CloudTransportError, MANIFEST_BACKUP_BLOB_NAME};
use crate::storage::schema::BACK_TO_SCHEMA_V10;
use crate::storage::sqlcipher::open_sqlcipher;
use crate::storage::vault_ops::{
    delete_file, download_file_to_memory, get_or_create_root, upload_file,
};
use crate::storage::{MetadataStore, Node, NodeId, NodeType, SyncError};
use crate::ui::commands_common::prepare_opened_vault;
use crate::ui::error::IpcError;
use crate::ui::state::AppState;
use crate::ui::sync_commands::pull_and_reconcile;
use crate::ui::types::ReconcileResult;
use crate::ui::vault_paths::vault_staging_dir;

/// Returns the ID of the top folder of the vault. It is created with the first file, so two devices can
/// have different ones.
pub(super) async fn root_of(device: &VaultOnDisk) -> Uuid {
    get_or_create_root(&*device.open_store().await)
        .await
        .expect("the vault must have a top folder")
}

async fn key_encryption_key(device: &VaultOnDisk) -> KeyEncryptionKey {
    device
        .session
        .with_key_encryption_key(|key| KeyEncryptionKey::from_bytes(*key))
        .await
        .expect("the vault must be open")
}

/// Adds a file that waits to be uploaded, and returns its ID. Its contents are its first name, so it can
/// be recognised after it got another name.
pub(super) async fn add_file(device: &VaultOnDisk, folder: Uuid, name: &str) -> Uuid {
    add_file_with(device, folder, name, name).await
}

async fn add_file_with(device: &VaultOnDisk, folder: Uuid, name: &str, contents: &str) -> Uuid {
    let source_directory = temp_dir();
    let source = source_directory.path().join("source");
    std::fs::write(&source, contents).unwrap();
    let pending = device.directory.join("staging/pending");
    std::fs::create_dir_all(&pending).unwrap();
    let node_id = Uuid::new_v4();
    upload_file(
        &source,
        node_id,
        Some(folder),
        name,
        1_700_000_000,
        1_700_000_000,
        &*device.open_store().await,
        &key_encryption_key(device).await,
        &pending,
        None,
    )
    .await
    .expect("the file must be added");
    node_id
}

async fn add_folder(device: &VaultOnDisk, name: &str) -> Uuid {
    let folder = Node {
        node_id: NodeId::new(Uuid::new_v4()),
        parent_id: Some(NodeId::new(root_of(device).await)),
        node_type: NodeType::Directory,
        name: name.to_owned(),
        created_at: 1_700_000_000,
        modified_at: 1_700_000_000,
        size_bytes: 0,
        file_key_wrapped: None,
    };
    let store = device.open_store().await;
    store.insert_node(&folder).await.unwrap();
    *folder.node_id.as_uuid()
}

/// Returns the name of the only blob of a small file.
async fn blob_of(device: &VaultOnDisk, node_id: Uuid) -> String {
    let chunks = device.open_store().await.get_chunks(node_id).await.unwrap();
    assert_eq!(chunks.len(), 1);
    chunks[0].blob_name.clone()
}

/// Opens every file in the vault, and returns the contents by path.
pub(super) async fn open_all_files(device: &VaultOnDisk) -> BTreeMap<String, String> {
    let store = device.open_store().await;
    let key = key_encryption_key(device).await;
    let staging = device.directory.join("staging");
    std::fs::create_dir_all(staging.join("cache")).unwrap();
    let mut files = BTreeMap::new();
    let mut folders = vec![(root_of(device).await, String::new())];
    while let Some((folder, path)) = folders.pop() {
        for node in store.list_children(folder).await.unwrap() {
            let node_id = *node.node_id.as_uuid();
            let node_path = format!("{path}{}", node.name);
            if node.node_type == NodeType::Directory {
                folders.push((node_id, format!("{node_path}/")));
                continue;
            }
            fetch_missing_file_blobs(node_id, &*store, &staging, &device.cloud, None)
                .await
                .unwrap_or_else(|error| panic!("{node_path} must be in the cloud: {error:?}"));
            let contents = download_file_to_memory(node_id, &*store, &key, &staging, None)
                .await
                .unwrap_or_else(|error| panic!("{node_path} must open: {error:?}"));
            let contents = String::from_utf8(contents.to_vec()).unwrap();
            let replaced = files.insert(node_path.clone(), contents);
            assert!(replaced.is_none(), "two files are called {node_path}");
        }
    }
    files
}

pub(super) fn files<const COUNT: usize>(
    expected: [(&str, &str); COUNT],
) -> BTreeMap<String, String> {
    expected
        .map(|(path, contents)| (path.to_owned(), contents.to_owned()))
        .into()
}

/// Clicks "Pull & Sync" on `device`, without the sync. It must be the device that created the vault,
/// because the command looks for the vault in the app's own folder. Then opens the vault again from disk.
async fn pull(device: &mut VaultOnDisk) -> Result<ReconcileResult, IpcError> {
    let cloud = device.cloud.clone();
    pull_from(device, |_| Arc::new(cloud)).await
}

/// Like [`pull`], from the cloud that `cloud_for` makes for the open session.
async fn pull_from(
    device: &mut VaultOnDisk,
    cloud_for: impl FnOnce(Arc<SessionManager>) -> Arc<dyn CloudTransport>,
) -> Result<ReconcileResult, IpcError> {
    let session = Arc::new(std::mem::replace(
        &mut device.session,
        test_session_manager(),
    ));
    let mut state = AppState::construct_default();
    state.session_manager = session.clone();
    state.swap_cloud_transport(cloud_for(session.clone())).await;
    let app = tauri::test::mock_app();
    app.manage(state);
    let result = pull_and_reconcile(Channel::new(|_| Ok(())), app.state()).await;
    session.lock().await;
    device.session = device
        .unlock(TEST_PASSWORD, device.key_file_path.clone())
        .await
        .expect("the vault must still open");
    result
}

/// Starts a sync that uploads the files, but can't send the list.
async fn send_files_without_the_list(device: &VaultOnDisk) {
    let cloud = CloudWithEvent {
        cloud: device.cloud.clone(),
        path_prefix: "manifest/",
        event: Event::UploadFails,
    };
    let result = device.sync_with(&cloud).await;
    assert!(result.is_err(), "the list must not arrive: {result:?}");
}

/// Lets both devices sync at the same moment, so that the list of `second` replaces the one of `first`.
/// Returns what is in the cloud then.
async fn replace_the_list_of(
    first: &VaultOnDisk,
    second: &VaultOnDisk,
) -> BTreeMap<String, Vec<u8>> {
    let before = contents_of(&first.cloud).await;
    second.sync_with(&second.cloud).await.expect("sync");
    let from_second = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;
    first.sync_with(&first.cloud).await.expect("sync");
    let mut in_cloud = contents_of(&first.cloud).await;
    in_cloud.extend(from_second);
    restore(&first.cloud, &in_cloud).await;
    in_cloud
}

/// Syncs `device`, and checks that a computer that fetches the vault then has exactly these files.
pub(super) async fn assert_synced_files(device: &VaultOnDisk, expected: BTreeMap<String, String>) {
    device
        .sync_with(&device.cloud)
        .await
        .expect("the sync after the pull must work");
    let fetched = device.fetch_on_second_device().await;
    assert_eq!(open_all_files(&fetched).await, expected);
}

/// The upload of the files can take hours. The list that another device sends meanwhile must not be
/// replaced, and the pull after that must keep the files that were just sent.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_of_another_device_during_an_upload_is_a_conflict_and_no_file_is_lost() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let after_the_sync = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;
    add_file(&first, root_of(&first).await, "first.txt").await;

    let cloud = CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix: "vault/",
        event: Event::OtherDeviceSyncs(after_the_sync.clone()),
    };
    let result = first.sync_with(&cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    assert_eq!(
        contents_of(&first.cloud).await[MANIFEST_BACKUP_BLOB_NAME],
        after_the_sync[MANIFEST_BACKUP_BLOB_NAME],
        "the list of the other device must still be there"
    );
    let pulled = pull(&mut first).await.expect("the pull must work");
    assert!(pulled.conflicts_renamed.is_empty());
    let both = files([("first.txt", "first.txt"), ("second.txt", "second.txt")]);
    assert_eq!(open_all_files(&first).await, both);
    assert_synced_files(&first, both).await;
}

/// The new key file couldn't be sent when it was changed, so the next sync does it. From then on another
/// device can fetch the vault, and add a file while the first one still uploads.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_of_a_device_that_just_got_the_new_keys_during_the_upload_is_a_conflict() {
    let mut first = create_vault_on_disk(Tier::Two).await;
    first.sync_with(&first.cloud).await.expect("sync");
    let without_connection = |path_prefix| CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix,
        event: Event::UploadFails,
    };
    let (_, _, cloud_has_new_keys) = rotate(&first, &without_connection("")).await;
    assert!(!cloud_has_new_keys);
    add_file(&first, root_of(&first).await, "first.txt").await;
    // This sync sends the new keys, but no files.
    let interrupted = first.sync_with(&without_connection("vault/")).await;
    assert!(interrupted.is_err(), "{interrupted:?}");
    let before = contents_of(&first.cloud).await;
    let second = first.fetch_on_second_device().await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let after_the_sync = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;

    let cloud = CloudWithEvent {
        cloud: first.cloud.clone(),
        path_prefix: "vault/",
        event: Event::OtherDeviceSyncs(after_the_sync),
    };
    let result = first.sync_with(&cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    pull(&mut first).await.expect("the pull must work");
    let both = files([("first.txt", "first.txt"), ("second.txt", "second.txt")]);
    assert_eq!(open_all_files(&first).await, both);
    assert_synced_files(&first, both).await;
}

/// Both devices check the cloud, and then send their lists. The counters are the same, so only the ID of
/// the sync shows that the list isn't the one that this device sent.
#[tokio::test(flavor = "multi_thread")]
async fn test_device_whose_list_was_replaced_notices_it_at_the_next_sync() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    add_file(&first, root_of(&first).await, "first.txt").await;
    let in_cloud = replace_the_list_of(&first, &second).await;

    let result = first.sync_with(&first.cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    assert_eq!(contents_of(&first.cloud).await, in_cloud);
    pull(&mut first).await.expect("the pull must work");
    let both = files([("first.txt", "first.txt"), ("second.txt", "second.txt")]);
    assert_eq!(open_all_files(&first).await, both);
    assert_synced_files(&first, both).await;
}

/// The second device keeps its own copy after the collision, and doesn't know that anything was wrong.
/// It must still get the file of the first one.
#[tokio::test(flavor = "multi_thread")]
async fn test_device_whose_list_was_kept_gets_the_files_of_the_other_one() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    add_file(&first, root_of(&first).await, "first.txt").await;
    first.sync_with(&first.cloud).await.expect("sync");
    let from_first = contents_of(&first.cloud).await;
    restore(&first.cloud, &before).await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let mut in_cloud = from_first;
    in_cloud.extend(contents_of(&first.cloud).await);
    restore(&first.cloud, &in_cloud).await;

    // The second device goes on as if nothing had happened, so its counter is higher now.
    add_file(&second, root_of(&second).await, "later.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let result = first.sync_with(&first.cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    pull(&mut first).await.expect("the pull must work");
    let all = files([
        ("first.txt", "first.txt"),
        ("later.txt", "later.txt"),
        ("second.txt", "second.txt"),
    ]);
    assert_synced_files(&first, all).await;
}

/// The list says that the file was deleted. That its blob is still in the cloud doesn't change that: a
/// storage can keep deleted files.
#[tokio::test(flavor = "multi_thread")]
async fn test_file_that_was_deleted_on_another_device_stays_deleted_after_a_pull() {
    let mut first = create_vault_on_disk(Tier::One).await;
    let root = root_of(&first).await;
    let deleted = add_file(&first, root, "deleted.txt").await;
    add_file(&first, root, "kept.txt").await;
    first.sync_with(&first.cloud).await.expect("sync");
    let with_the_file = contents_of(&first.cloud).await;
    let second = first.fetch_on_second_device().await;
    let staging = second.directory.join("staging");
    delete_file(deleted, &*second.open_store().await, &staging)
        .await
        .expect("the file must be deleted");
    second.sync_with(&second.cloud).await.expect("sync");
    let mut in_cloud = with_the_file;
    in_cloud.extend(contents_of(&first.cloud).await);
    restore(&first.cloud, &in_cloud).await;

    pull(&mut first).await.expect("the pull must work");

    let kept = files([("kept.txt", "kept.txt")]);
    assert_eq!(open_all_files(&first).await, kept);
    assert_synced_files(&first, kept).await;
}

/// Changes the database directly, for what the app itself never does.
async fn execute_sql(device: &VaultOnDisk, sql: &str) {
    open_sqlcipher(&device.vault_db_path, &device.sqlcipher_key().await)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
}

/// A list from version 0.1.10 or older has no history. The first sync after the update may replace it, unless
/// another device has synced since.
#[tokio::test(flavor = "multi_thread")]
async fn test_list_without_a_history_is_only_a_conflict_if_it_is_newer() {
    for is_newer in [false, true] {
        let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
        add_file(&first, root_of(&first).await, "first.txt").await;
        if is_newer {
            add_file(&second, root_of(&second).await, "second.txt").await;
            second.sync_with(&second.cloud).await.expect("sync");
        }
        execute_sql(&second, BACK_TO_SCHEMA_V10).await;
        let vault_id = Uuid::parse_str(&second.saved_header().vault_id).unwrap();
        upload_manifest_backup(
            &second.vault_db_path,
            &second.sqlcipher_key().await,
            second.manifest_key().await.expose(),
            &VaultId::from_uuid(vault_id),
            &second.cloud,
            &second.directory.join("staging"),
        )
        .await
        .expect("the old list must arrive");

        let result = first.sync_with(&first.cloud).await;

        if !is_newer {
            assert!(result.is_ok(), "{result:?}");
            continue;
        }
        assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
        pull(&mut first).await.expect("the pull must work");
        let both = files([("first.txt", "first.txt"), ("second.txt", "second.txt")]);
        assert_eq!(open_all_files(&first).await, both);
        assert_synced_files(&first, both).await;
    }
}

/// Until the list with a deletion is in the cloud, another device can still add the file again. So its blob
/// must stay until then.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_leaves_the_blob_of_a_deleted_file_in_the_cloud_until_the_sync() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let deleted = add_file(&first, root_of(&first).await, "deleted.txt").await;
    let path = blob_remote_path(&blob_of(&first, deleted).await);
    send_files_without_the_list(&first).await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let staging = first.directory.join("staging");
    delete_file(deleted, &*first.open_store().await, &staging)
        .await
        .expect("the file must be deleted");

    pull(&mut first).await.expect("the pull must work");
    assert!(contents_of(&first.cloud).await.contains_key(&path));

    first.sync_with(&first.cloud).await.expect("sync");
    assert!(!contents_of(&first.cloud).await.contains_key(&path));
}

/// Deletes a file on `device`, and syncs that until its blob is in no queue of deletions any more.
async fn delete_and_sync(device: &VaultOnDisk, node_id: Uuid) {
    let staging = device.directory.join("staging");
    delete_file(node_id, &*device.open_store().await, &staging)
        .await
        .expect("the file must be deleted");
    for _ in 0..2 {
        device.sync_with(&device.cloud).await.expect("sync");
    }
}

/// Small files can be kept in the list until the next sync packs them together. One that is added while a
/// sync uploads must survive the pull that follows.
#[tokio::test(flavor = "multi_thread")]
async fn test_small_file_that_is_not_packed_yet_is_kept_by_a_pull() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let pack_small_files =
        "UPDATE manifest_meta SET value = 'true' WHERE key = 'epoch_buffer_enabled'";
    execute_sql(&first, pack_small_files).await;
    let small = add_file(&first, root_of(&first).await, "small.txt").await;
    let chunks = first.open_store().await.get_chunks(small).await.unwrap();
    assert!(chunks.is_empty(), "it must not have a blob yet: {chunks:?}");

    pull(&mut first).await.expect("the pull must work");

    let both = files([("second.txt", "second.txt"), ("small.txt", "small.txt")]);
    assert_eq!(open_all_files(&first).await, both);
    assert_synced_files(&first, both).await;
}

/// The user makes a backup the storage of the vault. Its list was replaced in the old storage, but the
/// files on it were merged into the new one since. So it is old, and a pull would undo other changes.
#[tokio::test(flavor = "multi_thread")]
async fn test_old_list_in_a_backup_that_becomes_the_storage_is_not_a_conflict() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    add_file(&first, root_of(&first).await, "first.txt").await;
    let in_cloud = replace_the_list_of(&first, &second).await;
    // The backup was made before the list was replaced.
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&first, &backup).await.expect("backup"), 0);
    restore(&first.cloud, &in_cloud).await;
    pull(&mut first).await.expect("the pull must work");
    let connection = open_sqlcipher(&first.vault_db_path, &first.sqlcipher_key().await).unwrap();
    forget_seen_manifest(&connection).unwrap();

    let result = first.sync_with(&backup).await;

    assert!(result.is_ok(), "{result:?}");
}

/// Two devices can get the same new storage. What the other one sends there during the upload is new, also
/// if its counter is lower.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_of_another_device_to_the_same_new_storage_is_a_conflict() {
    let (first, second) = create_vault_on_two_devices(Tier::One).await;
    for _ in 0..2 {
        first.sync_with(&first.cloud).await.expect("sync");
    }
    for device in [&first, &second] {
        let sqlcipher_key = device.sqlcipher_key().await;
        let connection = open_sqlcipher(&device.vault_db_path, &sqlcipher_key).unwrap();
        forget_seen_manifest(&connection).unwrap();
    }
    let new_storage = MockCloudTransport::new();
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&new_storage).await.expect("sync");
    let after_the_sync = contents_of(&new_storage).await;
    add_file(&first, root_of(&first).await, "first.txt").await;

    let cloud = CloudWithEvent {
        cloud: MockCloudTransport::new(),
        path_prefix: "vault/",
        event: Event::OtherDeviceSyncs(after_the_sync),
    };
    let result = first.sync_with(&cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
}

/// If the list with a deletion is replaced at the same moment, no list shows any more that the file was
/// deleted. Then a pull keeps the file, although the cloud doesn't have its contents. They can be somewhere
/// else, such as in a backup, and without its place on the list nothing can open them. The user can delete
/// the file again.
#[tokio::test(flavor = "multi_thread")]
async fn test_file_without_contents_stays_on_the_list_until_it_is_deleted_again() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    let file = add_file(&first, root_of(&first).await, "first.txt").await;
    first.sync_with(&first.cloud).await.expect("sync");
    restore(&first.cloud, &before).await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");

    pull(&mut first).await.expect("the pull must work");
    let kept = first.open_store().await.get_node(file).await;
    assert_eq!(kept.expect("the file must be kept").name, "first.txt");

    delete_and_sync(&first, file).await;
    let expected = files([("second.txt", "second.txt")]);
    assert_synced_files(&first, expected).await;
}

/// A lock doesn't stop a pull, so it can go on when the same vault is opened again. Its list must stay then.
/// Without a pull, the list is from one that was stopped, and must go. So must the lists of a sync or a key
/// change that was stopped while it sent them.
#[tokio::test(flavor = "multi_thread")]
async fn test_opening_a_vault_only_removes_lists_that_nobody_uses_any_more() {
    let vault = create_vault_on_disk(Tier::One).await;
    let vault_id = vault.vault_id.to_uuid().to_string();
    let store = vault.open_store().await;
    let state = AppState::construct_default();
    let staging_dir = vault_staging_dir(&vault_id);
    let mut lists = vec![pulled_database_path(&staging_dir)];
    for directory in [&staging_dir, &staging_directory().await.unwrap()] {
        lists.push(directory.join("manifest-backup-staging.blob"));
        lists.push(directory.join("manifest-backup-staging.read-back"));
        // What rclone leaves when it is stopped during a download.
        lists.push(directory.join("manifest-backup-staging.read-back.e9d9ca26.partial"));
        lists.push(directory.join("vault-header-upload.read-back.e9d9ca26.partial"));
        lists.push(directory.join("manifest-backup-download.blob"));
        lists.push(directory.join("manifest-backup-download.blob.e9d9ca26.partial"));
        for database in [
            "manifest-export.e9d9ca26.db",
            "manifest-backup-conflict-probe.db",
        ] {
            lists.push(directory.join(database));
            lists.push(directory.join(format!("{database}-journal")));
        }
    }
    std::fs::create_dir_all(&staging_dir).unwrap();
    for list in &lists {
        std::fs::write(list, b"file names").unwrap();
    }

    let running_pull = state.sync_mutex.lock().await;
    prepare_opened_vault(&state, &store, &vault_id).await;
    assert!(lists.iter().all(|list| list.exists()));

    drop(running_pull);
    prepare_opened_vault(&state, &store, &vault_id).await;
    for list in &lists {
        assert!(!list.exists(), "{list:?}");
    }
}

/// A cloud during whose second download of the list the user does something else.
struct CloudWithSlowPull<Action> {
    cloud: MockCloudTransport,
    action: Mutex<Option<Action>>,
    downloads: AtomicU32,
}

impl<Action> CloudWithSlowPull<Action> {
    fn new(cloud: MockCloudTransport, action: Action) -> Arc<Self> {
        Arc::new(Self {
            cloud,
            action: Mutex::new(Some(action)),
            downloads: AtomicU32::new(0),
        })
    }
}

#[async_trait]
impl<Action: Future<Output = ()> + Send + 'static> CloudTransport for CloudWithSlowPull<Action> {
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        self.cloud.upload_blob(local_path, remote_path).await
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        if remote_path == MANIFEST_BACKUP_BLOB_NAME
            && self.downloads.fetch_add(1, Ordering::SeqCst) == 1
        {
            let action = self.action.lock().await.take();
            action.expect("it only happens once").await;
        }
        self.cloud
            .download_blob(remote_path, local_path, largest_size)
            .await
    }

    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.cloud.delete_for_good(remote_path).await
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.cloud.move_to_trash(remote_path).await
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

/// The user can lock the vault and open another one while the list is downloaded. The files that wait
/// must be looked up in the right vault, and the other vault must stay as it is.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_is_stopped_when_another_vault_is_opened_meanwhile() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let other = create_vault_on_disk(Tier::One).await;
    other.session.lock().await;
    add_file(&first, root_of(&first).await, "waiting.txt").await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let cloud = first.cloud.clone();
    let header_of_other_vault = other.header_path.clone();

    let result = pull_from(&mut first, |session| {
        CloudWithSlowPull::new(cloud, async move {
            session.lock().await;
            unlock_vault(TEST_PASSWORD, None, &header_of_other_vault, &session)
                .await
                .expect("the other vault must open");
        })
    })
    .await;

    assert!(
        matches!(result, Err(IpcError::VaultLocked(_))),
        "{result:?}"
    );
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&first).await, waiting);
    let left_behind = first.directory.join("staging/probe-reconcile.db");
    assert!(!left_behind.exists(), "it has the names of all files");
}

/// A recovery gives the vault new keys, but the downloaded list still has the old ones. In the place of the
/// vault's database, nothing could open it any more.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_is_stopped_when_the_vault_is_recovered_meanwhile() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let phrase = set_up_test_recovery(&first, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    add_file(&first, root_of(&first).await, "waiting.txt").await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let cloud = first.cloud.clone();
    let vault_db_path = first.vault_db_path.clone();
    let header = first.saved_header();

    let result = pull_from(&mut first, |session| {
        CloudWithSlowPull::new(cloud.clone(), async move {
            session.lock().await;
            let request = RecoverWithPhraseRequest {
                phrase: phrase.as_bytes(),
                vault_db_path,
                new_password_bytes: TEST_PASSWORD,
                new_key_file_path: None,
                argon2_params: test_parameters(),
                argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
                vault_location: VaultLocation::ThisComputer(header),
            };
            recover_with_phrase(request, &session, &cloud)
                .await
                .expect("the vault must be recovered");
        })
    })
    .await;

    assert!(result.is_err(), "{result:?}");
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&first).await, waiting);
}

/// A pull that was killed while it wrote to the downloaded list leaves a journal, which SQLite would play
/// back into the next list at the same place.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_works_after_one_that_was_killed_halfway() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let staging = first.directory.join("staging");
    std::fs::create_dir_all(&staging).unwrap();
    let working_directory = temp_dir();
    let killed = working_directory.path().join("probe-reconcile.db");
    std::fs::copy(&first.vault_db_path, &killed).unwrap();
    let connection = open_sqlcipher(&killed, &first.sqlcipher_key().await).unwrap();
    // The small cache makes SQLite write to the file before the end of the transaction.
    connection
        .execute_batch(
            "PRAGMA cache_size = 1;
             BEGIN;
             CREATE TABLE filler (contents BLOB);
             WITH RECURSIVE counter(number) AS (
                 SELECT 1 UNION ALL SELECT number + 1 FROM counter WHERE number < 200
             ) INSERT INTO filler SELECT randomblob(4000) FROM counter;",
        )
        .unwrap();
    for name in ["probe-reconcile.db", "probe-reconcile.db-journal"] {
        std::fs::copy(working_directory.path().join(name), staging.join(name)).unwrap();
    }
    drop(connection);
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");

    pull(&mut first).await.expect("the pull must work");

    let expected = files([("second.txt", "second.txt")]);
    assert_eq!(open_all_files(&first).await, expected);
}

/// An upload that stops halfway has sent some files, and the others still wait. A pull must keep both.
#[tokio::test(flavor = "multi_thread")]
async fn test_files_of_an_interrupted_upload_are_kept_by_a_pull() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let folder = add_folder(&first, "photos").await;
    add_file(&first, folder, "sent.jpg").await;
    let waiting = add_file(&first, folder, "waiting.jpg").await;
    let waiting_path = blob_remote_path(&blob_of(&first, waiting).await);
    let kind = CloudTransportErrorKind::AuthenticationFailed;
    first.cloud.inject_failure(&waiting_path, kind).await;
    let interrupted = first.sync_with(&first.cloud).await;
    assert!(
        matches!(&interrupted, Err(SyncError::PushUploadFailed { .. })),
        "{interrupted:?}"
    );
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");

    let result = first.sync_with(&first.cloud).await;
    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    pull(&mut first).await.expect("the pull must work");

    let all = files([
        ("photos/sent.jpg", "sent.jpg"),
        ("photos/waiting.jpg", "waiting.jpg"),
        ("second.txt", "second.txt"),
    ]);
    assert_eq!(open_all_files(&first).await, all);
    assert_synced_files(&first, all).await;
}

/// Files with the same name are all kept, also when it happens again.
#[tokio::test(flavor = "multi_thread")]
async fn test_files_with_the_same_name_are_all_kept() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    for (name, contents) in [("a.txt", "second"), ("a (conflicted copy).txt", "older")] {
        add_file_with(&second, root_of(&second).await, name, contents).await;
    }
    second.sync_with(&second.cloud).await.expect("sync");
    add_file_with(&first, root_of(&first).await, "a.txt", "first").await;

    let pulled = pull(&mut first).await.expect("the pull must work");

    let new_name = "a (conflicted copy) (conflicted copy).txt";
    assert_eq!(pulled.conflicts_renamed, [new_name]);
    let all = files([
        ("a.txt", "second"),
        ("a (conflicted copy).txt", "older"),
        (new_name, "first"),
    ]);
    assert_eq!(open_all_files(&first).await, all);
}

/// The name of a folder can be a file on the other device. A pull that fails because of that would fail
/// every time, and then the vault could never be synced again.
#[tokio::test(flavor = "multi_thread")]
async fn test_folder_with_the_name_of_a_file_in_the_cloud_is_kept() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    add_file(&second, root_of(&second).await, "notes").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let folder = add_folder(&first, "notes").await;
    add_file(&first, folder, "one.txt").await;
    add_file(&first, folder, "two.txt").await;

    pull(&mut first).await.expect("the pull must work");

    let all = files([
        ("notes", "notes"),
        ("notes (conflicted copy)/one.txt", "one.txt"),
        ("notes (conflicted copy)/two.txt", "two.txt"),
    ]);
    assert_eq!(open_all_files(&first).await, all);
    assert_synced_files(&first, all).await;
}

/// If the files can't be brought along, the vault must stay as it was. Otherwise they would be on no list
/// at all.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_that_fails_halfway_leaves_the_vault_as_it_was() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let root = root_of(&first).await;
    add_file(&first, root, "sent.txt").await;
    let before = contents_of(&first.cloud).await;
    first.sync_with(&first.cloud).await.expect("sync");
    let mut in_cloud = contents_of(&first.cloud).await;
    in_cloud.extend(before);
    restore(&first.cloud, &in_cloud).await;
    add_file(&first, root, "waiting.txt").await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    let own_files = files([("sent.txt", "sent.txt"), ("waiting.txt", "waiting.txt")]);

    // The list from the cloud takes no more files.
    let key = second.sqlcipher_key().await;
    open_sqlcipher(&second.vault_db_path, &key)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER full BEFORE INSERT ON chunks BEGIN SELECT RAISE(ABORT, 'full'); END",
        )
        .unwrap();
    second.sync_with(&second.cloud).await.expect("sync");
    pull(&mut first).await.expect_err("the pull must fail");
    assert_eq!(open_all_files(&first).await, own_files);
    let left_behind = first.directory.join("staging/probe-reconcile.db");
    assert!(!left_behind.exists(), "it has the names of all files");
}

/// A key change sends the list before the files that still wait. So another device can fetch a list that
/// has them already, and send it back.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_of_a_list_that_has_the_waiting_file_already_works() {
    let mut first = create_vault_on_disk(Tier::Two).await;
    first.sync_with(&first.cloud).await.expect("sync");
    add_file(&first, root_of(&first).await, "waiting.txt").await;
    let (_, _, cloud_has_new_keys) = rotate(&first, &first.cloud).await;
    assert!(cloud_has_new_keys);
    let second = first.fetch_on_second_device().await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");

    let result = first.sync_with(&first.cloud).await;
    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    pull(&mut first).await.expect("the pull must work");

    let both = files([("second.txt", "second.txt"), ("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&first).await, both);
    assert_synced_files(&first, both).await;
}

/// A backup has the same list as the storage, although the files aren't the same byte for byte. No other
/// device has synced then, so the user must not be told so.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_after_fetching_the_vault_from_a_backup_is_not_a_conflict() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    add_file(&vault, root_of(&vault).await, "file.txt").await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let backup = MockCloudTransport::new();
    assert_eq!(back_up(&vault, &backup).await.expect("backup"), 0);
    let storage = std::mem::replace(&mut vault.cloud, backup);

    let fetched = vault.fetch_on_second_device().await;

    let result = fetched.sync_with(&storage).await;
    assert!(result.is_ok(), "{result:?}");
}

/// A cloud that takes the list of files, and then never answers.
struct CloudThatNeverAnswers {
    cloud: MockCloudTransport,
    has_list: Notify,
}

#[async_trait]
impl CloudTransport for CloudThatNeverAnswers {
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        self.cloud.upload_blob(local_path, remote_path).await?;
        if remote_path == MANIFEST_BACKUP_BLOB_NAME {
            self.has_list.notify_one();
            std::future::pending::<()>().await;
        }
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
        self.cloud.delete_for_good(remote_path).await
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.cloud.move_to_trash(remote_path).await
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

/// Starts a sync, and stops the app when the list has arrived in the cloud.
async fn stop_while_the_list_is_sent(device: &VaultOnDisk) {
    let cloud = CloudThatNeverAnswers {
        cloud: device.cloud.clone(),
        has_list: Notify::new(),
    };
    tokio::select! {
        result = device.sync_with(&cloud) => panic!("the sync must not finish: {result:?}"),
        () = cloud.has_list.notified() => {}
    }
}

/// The app can be stopped when its list has arrived, but before it has noted that. The list is its own,
/// so that is not a conflict.
#[tokio::test(flavor = "multi_thread")]
async fn test_app_that_stopped_while_the_list_was_sent_recognises_its_own_list() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    add_file(&vault, root_of(&vault).await, "file.txt").await;
    stop_while_the_list_is_sent(&vault).await;

    let result = vault.sync_with(&vault.cloud).await;

    assert!(result.is_ok(), "{result:?}");
}

/// The connection can break after the list has arrived. The sync fails then, but the list is still its own.
#[tokio::test(flavor = "multi_thread")]
async fn test_device_recognises_its_own_list_if_only_the_answer_was_lost() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let cloud = CloudWithEvent {
        cloud: vault.cloud.clone(),
        path_prefix: "manifest/",
        event: Event::AnswerIsLost,
    };
    let result = vault.sync_with(&cloud).await;
    assert!(result.is_err(), "{result:?}");

    let result = vault.sync_with(&vault.cloud).await;

    assert!(result.is_ok(), "{result:?}");
}

/// If the app is stopped before its list has arrived, its counter is ahead of the cloud. The list that
/// another device sends then looks old, but it isn't.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_of_another_device_after_the_app_stopped_is_a_conflict() {
    let (mut first, second) = create_vault_on_two_devices(Tier::One).await;
    let before = contents_of(&first.cloud).await;
    add_file(&first, root_of(&first).await, "first.txt").await;
    for _ in 0..2 {
        stop_while_the_list_is_sent(&first).await;
        // The files have arrived, but not the list.
        let mut in_cloud = contents_of(&first.cloud).await;
        in_cloud.extend(before.clone());
        restore(&first.cloud, &in_cloud).await;
    }
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");

    let result = first.sync_with(&first.cloud).await;

    assert!(matches!(result, Err(SyncError::Conflict(_))), "{result:?}");
    pull(&mut first).await.expect("the pull must work");
    let both = files([("first.txt", "first.txt"), ("second.txt", "second.txt")]);
    assert_eq!(open_all_files(&first).await, both);
    assert_synced_files(&first, both).await;
}
