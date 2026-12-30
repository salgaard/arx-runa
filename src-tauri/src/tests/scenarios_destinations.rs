//! Scenario tests: multi-destination backup (Use Case 5).
//!
//! Tests the storage layer with two independent MockCloudTransport instances driven in sequence.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use uuid::Uuid;

use crate::auth::AuthenticationError;
use crate::auth::ceremonies::test_support::*;
use crate::crypto::{KeyEncryptionKey, ManifestKey, SqlcipherKey};
use crate::storage::cloud::backup::{
    BackupCounts, blob_remote_path, count_files_missing_from_backup, sync_to_destination,
};
use crate::storage::cloud::destination_session::{
    DestinationSession, insert_destination_session, list_destination_sessions,
};
use crate::storage::cloud::folder_check::forget_seen_manifest;
use crate::storage::cloud::login::Login;
use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport, OLD_LISTS};
use crate::storage::cloud::{
    CloudTransport, CloudTransportError, MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME,
};
use crate::storage::error::StorageError;
use crate::storage::schema::BACK_TO_SCHEMA_V10;
use crate::storage::sqlcipher::open_sqlcipher;
use crate::storage::{
    DestinationType, MetadataStore, SqlCipherMetadataStore, SyncConfig, SyncError, push_vault,
    upload_file,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Uploads a small test file into the vault manifest and staged blobs.
///
/// Blobs are written to `staging_pending` (`staging_dir/pending/`) so that
/// `push_vault` (called with `staging_dir`) can locate them.
pub(super) async fn stage_one_file(
    store: &SqlCipherMetadataStore,
    kek: &KeyEncryptionKey,
    staging_pending: &std::path::Path,
) -> (Uuid, crate::storage::Node) {
    let source_temp = temp_dir();
    let source_path = source_temp.path().join("data.bin");
    tokio::fs::write(&source_path, b"destination scenario test payload")
        .await
        .expect("source file must be writable");

    let node_id = Uuid::new_v4();
    let node = upload_file(
        &source_path,
        node_id,
        None,
        "data.bin",
        1_700_000_000,
        1_700_000_000,
        store,
        kek,
        staging_pending,
        None,
    )
    .await
    .expect("upload_file must succeed")
    .node;
    (node_id, node)
}

// ---------------------------------------------------------------------------
// UC5: destinations receive identical blob sets
// ---------------------------------------------------------------------------

/// Both destinations are pushed in sequence; their cloud blob-name sets are identical.
///
/// A file is staged for transport A only (its pending blob is deleted after upload). Transport B
/// receives an independent push of the same vault metadata — both should have the same manifest
/// and vault-header blobs, confirming that both get an identical vault structure.
#[tokio::test(flavor = "multi_thread")]
async fn test_destinations_receive_identical_blob_sets_after_sync() {
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
    let sync_config = SyncConfig::default();

    // Open two independent metadata stores pointing at the same vault DB (simulating two
    // destination sessions reading the same local manifest).
    let store_a =
        SqlCipherMetadataStore::open_with_bytes(&vault.vault_db_path, &derived.sqlcipher_key)
            .await
            .expect("store A must open");
    let store_b =
        SqlCipherMetadataStore::open_with_bytes(&vault.vault_db_path, &derived.sqlcipher_key)
            .await
            .expect("store B must open");
    let staging_a = temp_dir();
    let staging_b = temp_dir();

    let transport_a = MockCloudTransport::new();
    let transport_b = MockCloudTransport::new();

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store_a,
        &transport_a,
        &vault.header,
        staging_a.path(),
        &sync_config,
        None,
    )
    .await
    .expect("push to transport A must succeed");

    // As when the vault gets another storage.
    let connection = open_sqlcipher(&vault.vault_db_path, &sqlcipher_key).unwrap();
    forget_seen_manifest(&connection).unwrap();

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store_b,
        &transport_b,
        &vault.header,
        staging_b.path(),
        &sync_config,
        None,
    )
    .await
    .expect("push to transport B must succeed");

    let mut blobs_a = transport_a
        .list_blobs("")
        .await
        .expect("list_blobs transport A must succeed");
    let mut blobs_b = transport_b
        .list_blobs("")
        .await
        .expect("list_blobs transport B must succeed");

    blobs_a.sort();
    blobs_b.sort();

    assert_eq!(
        blobs_a, blobs_b,
        "both destinations must carry the same blob names"
    );
}

// ---------------------------------------------------------------------------
// UC5: blob absent after delete + sync
// ---------------------------------------------------------------------------

/// After a file is deleted from the manifest and the vault is pushed, the chunk blob is absent
/// from the cloud transport (pending_deletions drained).
#[tokio::test(flavor = "multi_thread")]
async fn test_destination_blob_absent_after_delete_and_sync() {
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);
    let sync_config = SyncConfig::default();

    let store =
        SqlCipherMetadataStore::open_with_bytes(&vault.vault_db_path, &derived.sqlcipher_key)
            .await
            .expect("store must open");
    let staging = temp_dir();
    let staging_pending = staging.path().join("pending");
    tokio::fs::create_dir_all(&staging_pending)
        .await
        .expect("staging/pending must be created");

    let transport = vault.cloud.clone();
    let (node_id, _) = stage_one_file(&store, &kek, &staging_pending).await;

    // First push — chunk blob lands in cloud.
    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &sync_config,
        None,
    )
    .await
    .expect("first push must succeed");

    let blobs_before = transport
        .list_blobs("vault/")
        .await
        .expect("list_blobs must succeed after first push");
    assert!(
        !blobs_before.is_empty(),
        "chunk blob must be present in cloud after first push"
    );

    // Delete node from manifest — enqueues pending_deletions.
    store
        .delete_node(node_id)
        .await
        .expect("delete_node must succeed");

    // Second push — pending_deletions drained, blob removed from cloud.
    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &sync_config,
        None,
    )
    .await
    .expect("second push must succeed");

    let blobs_after = transport
        .list_blobs("vault/")
        .await
        .expect("list_blobs must succeed after second push");
    assert!(
        blobs_after.is_empty(),
        "chunk blob must be absent from cloud after delete + push"
    );
}

// ---------------------------------------------------------------------------
// UC5: failure on one destination does not block the other
// ---------------------------------------------------------------------------

/// A manifest-upload failure on destination A is isolated — destination B receives a complete
/// successful push.
#[tokio::test(flavor = "multi_thread")]
async fn test_sync_failure_on_one_destination_does_not_prevent_other_destination_sync() {
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
    let sync_config = SyncConfig::default();

    let store =
        SqlCipherMetadataStore::open_with_bytes(&vault.vault_db_path, &derived.sqlcipher_key)
            .await
            .expect("store must open");
    let staging = temp_dir();

    let transport_a = MockCloudTransport::new();
    let transport_b = MockCloudTransport::new();

    // Inject a one-shot Timeout failure on transport A for the manifest backup upload.
    transport_a
        .inject_failure(MANIFEST_BACKUP_BLOB_NAME, CloudTransportErrorKind::Timeout)
        .await;

    // Push to transport A — must fail during manifest backup upload.
    let result_a = push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport_a,
        &vault.header,
        staging.path(),
        &sync_config,
        None,
    )
    .await;
    assert!(
        result_a.is_err(),
        "push to transport A must fail due to injected manifest timeout"
    );

    // Push to transport B — must succeed independently.
    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport_b,
        &vault.header,
        staging.path(),
        &sync_config,
        None,
    )
    .await
    .expect("push to transport B must succeed independently of transport A failure");

    let blobs_b = transport_b
        .list_blobs("")
        .await
        .expect("list_blobs on transport B must succeed");
    assert!(
        blobs_b.contains(&MANIFEST_BACKUP_BLOB_NAME.to_owned()),
        "transport B must have the manifest backup blob after successful push"
    );
}

// ---------------------------------------------------------------------------
// UC5: every file reaches the backup
// ---------------------------------------------------------------------------

const BACKUP_ID: &str = "backup-destination";

pub(super) fn destination(destination_id: &str, is_primary: bool) -> DestinationSession {
    DestinationSession {
        destination_id: destination_id.to_owned(),
        label: destination_id.to_owned(),
        destination_type: DestinationType::Cloud,
        login: Login::new("s3", [("access_key_id", destination_id)]),
        bucket: "bucket".to_owned(),
        path_prefix: "vault".to_owned(),
        is_primary,
        device_id: None,
    }
}

type Progress<'a> = dyn Fn(u32, u32, Option<&str>) + Send + Sync + 'a;

/// A vault with a primary storage and one backup.
struct VaultWithBackup {
    vault: TierOneVault,
    store: SqlCipherMetadataStore,
    sqlcipher_key: SqlcipherKey,
    manifest_key: ManifestKey,
    key_encryption_key: KeyEncryptionKey,
    staging: tempfile::TempDir,
    primary: MockCloudTransport,
    backup: MockCloudTransport,
}

impl VaultWithBackup {
    async fn create() -> Self {
        let vault = create_tier_one_vault().await;
        let derived = derive_vault_keys_tier_one(&vault);
        let store =
            SqlCipherMetadataStore::open_with_bytes(&vault.vault_db_path, &derived.sqlcipher_key)
                .await
                .unwrap();
        for (destination_id, is_primary) in [("primary-destination", true), (BACKUP_ID, false)] {
            insert_destination_session(&store, &destination(destination_id, is_primary))
                .await
                .unwrap();
        }
        let staging = temp_dir();
        tokio::fs::create_dir_all(staging.path().join("pending"))
            .await
            .unwrap();
        Self {
            primary: vault.cloud.clone(),
            vault,
            store,
            sqlcipher_key: SqlcipherKey::from_bytes(derived.sqlcipher_key),
            manifest_key: ManifestKey::from_bytes(derived.manifest_key),
            key_encryption_key: KeyEncryptionKey::from_bytes(derived.key_encryption_key),
            staging,
            backup: MockCloudTransport::new(),
        }
    }

    /// Adds a small file and returns the names of its blobs, which is only one.
    async fn add_file(&self) -> Vec<String> {
        self.add_file_of(100).await
    }

    /// Adds a file of this size and returns the names of its blobs.
    async fn add_file_of(&self, size: usize) -> Vec<String> {
        let source = temp_dir();
        let source_path = source.path().join("data.bin");
        tokio::fs::write(&source_path, vec![7; size]).await.unwrap();
        let node_id = Uuid::new_v4();
        upload_file(
            &source_path,
            node_id,
            None,
            &format!("{node_id}.bin"),
            1_700_000_000,
            1_700_000_000,
            &self.store,
            &self.key_encryption_key,
            &self.staging.path().join("pending"),
            None,
        )
        .await
        .unwrap();
        let chunks = self.store.get_chunks(node_id).await.unwrap();
        chunks.into_iter().map(|chunk| chunk.blob_name).collect()
    }

    async fn push(&self) -> Result<(), SyncError> {
        self.push_with(None).await
    }

    async fn push_with(&self, progress: Option<&Progress<'_>>) -> Result<(), SyncError> {
        push_vault(
            &self.vault.vault_db_path,
            &self.sqlcipher_key,
            &self.manifest_key,
            &self.store,
            &self.primary,
            &self.vault.header,
            self.staging.path(),
            &SyncConfig::default(),
            progress,
        )
        .await
        .map(|_| ())
    }

    async fn back_up(&self) -> BackupCounts {
        let backup = self.back_up_to(&self.backup).await;
        backup.expect("the backup must run")
    }

    async fn back_up_to(&self, backup: &dyn CloudTransport) -> Result<BackupCounts, SyncError> {
        let blobs = self.store.list_sync_chunks().await.unwrap();
        let all_blob_names: HashSet<String> =
            blobs.into_iter().map(|blob| blob.blob_name).collect();
        let downloads = temp_dir();
        sync_to_destination(
            BACKUP_ID,
            &all_blob_names,
            backup,
            &self.primary,
            &self.store,
            &self.vault.vault_db_path,
            &self.sqlcipher_key,
            &self.manifest_key,
            &self.vault.vault_id,
            &self.vault.header,
            self.staging.path(),
            downloads.path(),
            &|_, _, _| {},
        )
        .await
    }

    async fn queued(&self) -> Vec<String> {
        self.store.list_pending_backups(BACKUP_ID).await.unwrap()
    }

    async fn failures(&self) -> u32 {
        let counts = self.store.get_backup_failure_counts().await.unwrap();
        counts.iter().map(|(_, count)| count).sum()
    }

    async fn blobs_in_backup(&self) -> Vec<String> {
        self.backup.list_blobs("vault/").await.unwrap()
    }
}

/// Sorted paths of these blobs in a cloud folder.
fn paths_of(blob_names: &[&String]) -> Vec<String> {
    let mut paths: Vec<String> = blob_names
        .iter()
        .map(|name| blob_remote_path(name))
        .collect();
    paths.sort();
    paths
}

/// The next sync finds the files that got through in the primary storage, and doesn't send them again. The
/// backup needs them all the same.
#[tokio::test(flavor = "multi_thread")]
async fn test_push_interrupted_halfway_still_queues_every_file_for_the_backup() {
    let vault = VaultWithBackup::create().await;
    let (first, second) = (
        vault.add_file().await.remove(0),
        vault.add_file().await.remove(0),
    );
    vault
        .primary
        .inject_failure(
            &blob_remote_path(&second),
            CloudTransportErrorKind::Other("connection dropped".to_owned()),
        )
        .await;

    vault.push().await.expect_err("the first sync must fail");
    vault.push().await.expect("the next sync must work");

    let mut expected = vec![first.clone(), second.clone()];
    expected.sort();
    assert_eq!(vault.queued().await, expected);
    assert_eq!(vault.back_up().await.uploaded, 2);
    assert_eq!(vault.blobs_in_backup().await, paths_of(&[&first, &second]));
    assert!(vault.queued().await.is_empty());
}

/// The folder of the backup can be in the trash. The backup must not be shown as in sync then.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_that_does_not_show_its_files_is_a_failure_until_it_does() {
    let vault = VaultWithBackup::create().await;
    let blob_name = vault.add_file().await.remove(0);
    vault.push().await.expect("the sync must work");

    vault.backup.lose_uploads_to(Some("")).await;
    let counts = vault.back_up().await;
    assert!(counts.failed > 0);
    assert!(vault.failures().await > 0);

    vault.backup.lose_uploads_to(None).await;
    assert_eq!(vault.back_up().await.failed, 0);
    assert_eq!(vault.failures().await, 0);
    assert_eq!(vault.blobs_in_backup().await, paths_of(&[&blob_name]));
}

/// A new backup gets every file in its queue, also those that wait for the first sync.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_copies_a_file_that_is_only_on_this_computer() {
    let vault = VaultWithBackup::create().await;
    let blob_name = vault.add_file().await.remove(0);
    vault
        .store
        .bulk_insert_pending_backup(std::slice::from_ref(&blob_name), BACKUP_ID)
        .await
        .unwrap();

    let counts = vault.back_up().await;

    assert_eq!((counts.uploaded, counts.failed), (1, 0));
    assert_eq!(vault.blobs_in_backup().await, paths_of(&[&blob_name]));
    vault
        .push()
        .await
        .expect("the file must still reach the primary storage");
    assert_eq!(
        vault.primary.list_blobs("vault/").await.unwrap(),
        paths_of(&[&blob_name])
    );
}

/// Backups that lost files to an interrupted sync have nothing in the queue.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_that_misses_a_file_is_repaired() {
    let vault = VaultWithBackup::create().await;
    let (first, second) = (
        vault.add_file().await.remove(0),
        vault.add_file().await.remove(0),
    );
    vault.push().await.unwrap();
    vault.back_up().await;

    for lost in [vec![&first], vec![&first, &second]] {
        for blob_name in &lost {
            vault
                .backup
                .delete_for_good(&blob_remote_path(blob_name))
                .await
                .unwrap();
        }
        assert!(vault.queued().await.is_empty());

        assert_eq!(vault.back_up().await.uploaded, lost.len() as u32);
        assert_eq!(vault.blobs_in_backup().await, paths_of(&[&first, &second]));
    }
}

/// Without anything in it, a backup looks like a drive that isn't connected: rclone finds
/// neither the header nor the blobs. Only the folder that takes files gets the whole vault.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_that_was_emptied_is_filled_but_a_missing_drive_is_not() {
    let vault = VaultWithBackup::create().await;
    let blob_name = vault.add_file().await.remove(0);
    vault.push().await.unwrap();
    vault.back_up().await;
    for path in vault.backup.list_blobs("").await.unwrap() {
        vault.backup.delete_for_good(&path).await.unwrap();
    }
    let not_found = CloudTransportErrorKind::NotFound;

    // Both the check of the folder and the upload of the header fail.
    vault
        .backup
        .inject_failures(VAULT_HEADER_BLOB_NAME, not_found.clone(), 2)
        .await;
    vault
        .backup
        .inject_failure("vault/", not_found.clone())
        .await;
    let counts = vault.back_up().await;
    assert_eq!((counts.uploaded, counts.failed), (0, 1));
    assert!(vault.queued().await.is_empty());

    vault.backup.inject_failure("vault/", not_found).await;
    let counts = vault.back_up().await;
    assert_eq!((counts.uploaded, counts.failed), (1, 0));
    assert_eq!(vault.blobs_in_backup().await, paths_of(&[&blob_name]));
}

/// The queue is part of the vault in the cloud, so another device gets it too. That device
/// must not download and upload everything again.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_skips_queued_files_that_are_already_there() {
    let vault = VaultWithBackup::create().await;
    let blob_name = vault.add_file().await.remove(0);
    vault.push().await.unwrap();
    vault.back_up().await;
    vault
        .store
        .bulk_insert_pending_backup(std::slice::from_ref(&blob_name), BACKUP_ID)
        .await
        .unwrap();

    let counts = vault.back_up().await;

    assert_eq!((counts.uploaded, counts.failed), (0, 0));
    assert!(vault.queued().await.is_empty());
}

// ---------------------------------------------------------------------------
// What the storages keep of deleted and replaced files
// ---------------------------------------------------------------------------

/// If the app deletes a blob by mistake, the user can still get it back from the provider.
#[tokio::test(flavor = "multi_thread")]
async fn test_deleted_files_go_to_the_trash_in_the_storage_and_the_backup() {
    let vault = VaultWithBackup::create().await;
    let pending = vault.staging.path().join("pending");
    let (node_id, _) = stage_one_file(&vault.store, &vault.key_encryption_key, &pending).await;
    let blob_name = vault.store.get_chunks(node_id).await.unwrap()[0]
        .blob_name
        .clone();
    vault.push().await.unwrap();
    vault.back_up().await;

    vault.store.delete_node(node_id).await.unwrap();
    vault.push().await.unwrap();
    assert_eq!(vault.back_up().await.deleted, 1);

    for storage in [&vault.primary, &vault.backup] {
        assert!(storage.list_blobs("vault/").await.unwrap().is_empty());
        assert_eq!(storage.trash().await, paths_of(&[&blob_name]));
    }
}

/// A large file has hundreds of blobs, and the bar stood still until the last one was there or gone.
#[tokio::test(flavor = "multi_thread")]
async fn test_progress_of_a_sync_counts_each_upload_and_each_deletion() {
    let vault = VaultWithBackup::create().await;
    let pending = vault.staging.path().join("pending");
    let mut deleted = Vec::new();
    for _ in 0..3 {
        let (node_id, _) = stage_one_file(&vault.store, &vault.key_encryption_key, &pending).await;
        deleted.push(node_id);
    }
    vault.push().await.unwrap();
    for node_id in deleted {
        vault.store.delete_node(node_id).await.unwrap();
    }
    vault.add_file().await;
    vault.add_file().await;

    let steps = std::sync::Mutex::new(Vec::new());
    let note = |done, total, _: Option<&str>| steps.lock().unwrap().push((done, total));
    vault.push_with(Some(&note)).await.unwrap();

    let mut steps = steps.into_inner().unwrap();
    steps.dedup();
    let expected: Vec<_> = (0..=5).map(|done| (done, 5)).collect();
    assert_eq!(steps, expected);
}

/// Up to version 0.1.10, a backup could keep the contents of deleted files, but nobody could open them.
/// Such a backup now works like every other one.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_that_kept_deleted_files_loses_them_at_the_next_sync() {
    let mut vault = VaultWithBackup::create().await;
    let pending = vault.staging.path().join("pending");
    let (node_id, _) = stage_one_file(&vault.store, &vault.key_encryption_key, &pending).await;
    let kept = vault.add_file().await.remove(0);
    vault.push().await.unwrap();
    vault.back_up().await;
    vault.store.delete_node(node_id).await.unwrap();
    vault.push().await.unwrap();
    assert_eq!(vault.blobs_in_backup().await.len(), 2);
    vault
        .store
        .with_connection_blocking(|conn| {
            conn.execute_batch(BACK_TO_SCHEMA_V10)
                .and_then(|()| {
                    conn.execute_batch(
                        "UPDATE destination_sessions SET backup_mode = 'accumulating'
                         WHERE is_primary = 0;
                         UPDATE destination_sessions SET rclone_config_blob =
                             '[old name]' || char(10) || 'type = s3' || char(10) ||
                             'access_key_id = ' || destination_id || char(10);
                         INSERT INTO destination_sessions (destination_id, label, destination_type,
                             rclone_config_blob, created_at)
                         VALUES ('unreadable', 'a', 'cloud', 'type = s3', 0)",
                    )
                })
                .map_err(StorageError::from_rusqlite)
        })
        .await
        .unwrap();

    let keys = derive_vault_keys_tier_one(&vault.vault);
    vault.store =
        SqlCipherMetadataStore::open_with_bytes(&vault.vault.vault_db_path, &keys.sqlcipher_key)
            .await
            .expect("the vault must still open");

    let mode_columns = vault.store.with_connection_blocking(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('destination_sessions')
             WHERE name = 'backup_mode'",
            [],
            |row| row.get::<_, u32>(0),
        )
        .map_err(StorageError::from_rusqlite)
    });
    assert_eq!(mode_columns.await.unwrap(), 0);
    // The logins from then are still there, except one that nobody can read.
    let destinations = list_destination_sessions(&vault.store).await.unwrap();
    assert_eq!(destinations.len(), 2);
    for found in destinations {
        let expected = destination(&found.destination_id, found.is_primary);
        assert_eq!(found.login, expected.login);
        assert_eq!(found.is_primary, found.destination_id != BACKUP_ID);
    }
    let counts = vault.back_up().await;
    assert_eq!((counts.deleted, counts.failed), (1, 0));
    assert_eq!(vault.blobs_in_backup().await, paths_of(&[&kept]));
}

/// Whoever recovers the vault from the backup gets the list that is there, so its files must open.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_keeps_deleted_files_until_it_has_the_new_list() {
    let vault = VaultWithBackup::create().await;
    let pending = vault.staging.path().join("pending");
    let (node_id, _) = stage_one_file(&vault.store, &vault.key_encryption_key, &pending).await;
    vault.push().await.unwrap();
    vault.back_up().await;
    let before = vault.blobs_in_backup().await;
    vault.store.delete_node(node_id).await.unwrap();
    vault.push().await.unwrap();

    vault
        .backup
        .inject_failure(MANIFEST_BACKUP_BLOB_NAME, CloudTransportErrorKind::Timeout)
        .await;
    let counts = vault.back_up().await;
    assert_eq!((counts.deleted, counts.failed), (0, 1));
    assert_eq!(vault.blobs_in_backup().await, before);

    assert_eq!(vault.back_up().await.deleted, 1);
    assert!(vault.blobs_in_backup().await.is_empty());
}

/// Old lists must not stay in a backup either. But a backup that has everything has worked, also if they
/// can't be removed.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_backup_keeps_no_old_lists() {
    let vault = VaultWithBackup::create().await;
    vault.add_file().await;
    vault.push().await.unwrap();
    vault.back_up().await;
    vault
        .backup
        .inject_failure(OLD_LISTS, CloudTransportErrorKind::AuthenticationFailed)
        .await;

    assert_eq!(vault.back_up().await.failed, 0);
    assert_eq!(
        vault.backup.old_versions().await,
        [MANIFEST_BACKUP_BLOB_NAME]
    );
    assert_eq!(vault.back_up().await.failed, 0);
    assert!(vault.backup.old_versions().await.is_empty());
}

/// Reading the whole folder costs time and money, so it isn't done at every sync.
#[tokio::test(flavor = "multi_thread")]
async fn test_the_trash_is_emptied_once_a_day_in_the_storage_and_the_backup() {
    let vault = VaultWithBackup::create().await;
    for _ in 0..2 {
        vault.push().await.unwrap();
        vault.back_up().await;
    }
    assert_eq!(vault.primary.trash_emptied(), 1);
    assert_eq!(vault.backup.trash_emptied(), 1);
}

// ---------------------------------------------------------------------------
// UC5: a backup that isn't complete says so
// ---------------------------------------------------------------------------

/// Without the manifest and the header, the files in the backup can't be recovered.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_without_manifest_or_folder_check_counts_as_failed_until_it_works() {
    let vault = VaultWithBackup::create().await;
    vault.add_file().await;
    vault.push().await.unwrap();

    // The header is read first, to check whose folder it is, so that is what fails for it.
    for path in [MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME, "vault/"] {
        // Listing the backup is tried three times.
        let times = if path == "vault/" { 3 } else { 1 };
        vault
            .backup
            .inject_failures(path, CloudTransportErrorKind::AuthenticationFailed, times)
            .await;

        assert_eq!(vault.back_up().await.failed, 1, "{path} failed");
        assert_eq!(vault.failures().await, 1, "{path} must show as a failure");

        assert_eq!(vault.back_up().await.failed, 0, "{path} works again");
        assert_eq!(vault.failures().await, 0, "{path} must not show any more");
    }
}

/// The backup can't be completed when the primary storage doesn't give the file.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_of_a_file_the_primary_does_not_give_counts_as_failed_and_is_retried() {
    for error in [
        CloudTransportErrorKind::NotFound,
        CloudTransportErrorKind::AuthenticationFailed,
    ] {
        let vault = VaultWithBackup::create().await;
        let blob_name = vault.add_file().await.remove(0);
        vault.push().await.unwrap();
        vault
            .primary
            .inject_failure(&blob_remote_path(&blob_name), error.clone())
            .await;

        let counts = vault.back_up().await;
        assert_eq!((counts.uploaded, counts.failed), (0, 1), "{error:?}");
        assert_eq!(vault.failures().await, 1, "{error:?}");
        assert_eq!(vault.queued().await, [blob_name], "{error:?}");

        let counts = vault.back_up().await;
        assert_eq!((counts.uploaded, counts.failed), (1, 0), "{error:?}");
        assert_eq!(vault.failures().await, 0, "{error:?}");
    }
}

// ---------------------------------------------------------------------------
// UC5: making a backup the primary storage
// ---------------------------------------------------------------------------

/// The user is warned about files that only the old primary storage has. Files that still wait
/// on the computer are uploaded to the new one, so they don't count.
#[tokio::test(flavor = "multi_thread")]
async fn test_files_missing_from_backup_are_counted_once_and_without_waiting_files() {
    let vault = VaultWithBackup::create().await;
    let missing = async || {
        count_files_missing_from_backup(
            &vault.store,
            vault.staging.path(),
            &vault.backup,
            &vault.vault.header,
        )
        .await
    };

    let small = vault.add_file().await;
    let large = vault.add_file_of(TEST_CHUNK_SIZE_BYTES as usize + 1).await;
    assert_eq!(large.len(), 2, "the large file must have two blobs");
    assert_eq!(missing().await.unwrap(), 0, "both files still wait here");

    vault.push().await.unwrap();
    assert_eq!(missing().await.unwrap(), 2, "the backup is empty");

    vault.back_up().await;
    vault.add_file().await;
    assert_eq!(missing().await.unwrap(), 0, "the backup has what it needs");

    for blob_name in &large {
        vault
            .backup
            .delete_for_good(&blob_remote_path(blob_name))
            .await
            .unwrap();
        assert_eq!(missing().await.unwrap(), 1, "one file isn't complete");
    }
    vault
        .backup
        .delete_for_good(&blob_remote_path(&small[0]))
        .await
        .unwrap();
    assert_eq!(missing().await.unwrap(), 2);

    vault
        .backup
        .inject_failure("vault/", CloudTransportErrorKind::Timeout)
        .await;
    assert!(
        matches!(missing().await, Err(SyncError::Transport { .. })),
        "a backup that can't be checked must not count as complete"
    );
}

/// A cloud that never answers when it is asked for its files.
#[derive(Default)]
struct SilentCloud {
    asked: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl CloudTransport for SilentCloud {
    async fn upload_blob(&self, _: &Path, _: &str) -> Result<(), CloudTransportError> {
        unreachable!("the check changes nothing")
    }

    async fn download_blob(&self, _: &str, _: &Path, _: u64) -> Result<(), CloudTransportError> {
        self.asked.notify_one();
        std::future::pending().await
    }

    async fn delete_for_good(&self, _: &str) -> Result<(), CloudTransportError> {
        unreachable!("the check changes nothing")
    }

    async fn move_to_trash(&self, _: &str) -> Result<(), CloudTransportError> {
        unreachable!("the check changes nothing")
    }

    async fn look_up(
        &self,
        _: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        unreachable!("the check uploads nothing")
    }

    async fn list_blobs(&self, _: &str) -> Result<Vec<String>, CloudTransportError> {
        self.asked.notify_one();
        std::future::pending().await
    }
}

/// A cloud that says nothing any more after some calls. Each call then ends after five minutes, as with a real one.
pub(super) struct StopsAnswering {
    cloud: MockCloudTransport,
    answers_left: std::sync::atomic::AtomicUsize,
    pub(super) has_stopped: tokio::sync::Notify,
}

impl StopsAnswering {
    pub(super) fn after(answers: usize, cloud: &MockCloudTransport) -> Self {
        Self {
            cloud: cloud.clone(),
            answers_left: answers.into(),
            has_stopped: tokio::sync::Notify::new(),
        }
    }

    async fn answer_or_stop(&self) -> Result<(), CloudTransportError> {
        use std::sync::atomic::Ordering::SeqCst;
        let one_less = |left: usize| left.checked_sub(1);
        if self
            .answers_left
            .try_update(SeqCst, SeqCst, one_less)
            .is_ok()
        {
            return Ok(());
        }
        self.has_stopped.notify_one();
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        Err(CloudTransportError::Timeout)
    }
}

#[async_trait::async_trait]
impl CloudTransport for StopsAnswering {
    async fn upload_blob(&self, from: &Path, to: &str) -> Result<(), CloudTransportError> {
        self.answer_or_stop().await?;
        self.cloud.upload_blob(from, to).await
    }

    async fn download_blob(
        &self,
        from: &str,
        to: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        self.answer_or_stop().await?;
        self.cloud.download_blob(from, to, largest_size).await
    }

    async fn delete_for_good(&self, path: &str) -> Result<(), CloudTransportError> {
        self.answer_or_stop().await?;
        self.cloud.delete_for_good(path).await
    }

    async fn move_to_trash(&self, path: &str) -> Result<(), CloudTransportError> {
        self.answer_or_stop().await?;
        self.cloud.move_to_trash(path).await
    }

    async fn look_up(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        self.answer_or_stop().await?;
        self.cloud.look_up(paths).await
    }

    async fn list_blobs(&self, folder: &str) -> Result<Vec<String>, CloudTransportError> {
        self.answer_or_stop().await?;
        self.cloud.list_blobs(folder).await
    }
}

/// A lock drops the backup wherever it is. The next one must do the rest, and nothing may count as failed: the
/// backup used to go on after the lock, and noted a failure for every file that was left.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_that_a_lock_stops_anywhere_is_complete_after_the_next_one() {
    let vault = VaultWithBackup::create().await;
    let pending = vault.staging.path().join("pending");
    let add_file = || stage_one_file(&vault.store, &vault.key_encryption_key, &pending);
    let (mut old_file, _) = add_file().await;
    vault.push().await.unwrap();
    vault.back_up().await;

    for answers in 0.. {
        // The backup has a file to copy and one to delete.
        let (new_file, _) = add_file().await;
        vault.store.delete_node(old_file).await.unwrap();
        vault.push().await.unwrap();
        let blob = vault.store.get_chunks(new_file).await.unwrap().remove(0);

        let cloud = StopsAnswering::after(answers, &vault.backup);
        let is_done = tokio::select! {
            result = vault.back_up_to(&cloud) => result.is_ok(),
            () = cloud.has_stopped.notified() => false,
        };
        assert_eq!(vault.failures().await, 0, "stopped after {answers} answers");

        let counts = vault.back_up().await;
        assert_eq!((counts.failed, vault.failures().await), (0, 0));
        assert_eq!(vault.queued().await, [""; 0]);
        assert_eq!(vault.blobs_in_backup().await, paths_of(&[&blob.blob_name]));
        old_file = new_file;
        if is_done {
            assert!(answers > 5, "only {answers} steps");
            return;
        }
    }
}

/// Checking a slow backup can take minutes. The lock must not wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_stops_the_check_of_a_backup() {
    let vault = VaultWithBackup::create().await;
    vault.add_file().await;
    vault.push().await.unwrap();
    let session = &vault.vault.session;

    let backup = SilentCloud::default();
    let open_vault = session.vault().unwrap();
    let check = open_vault.run(async |_| {
        count_files_missing_from_backup(
            &vault.store,
            vault.staging.path(),
            &backup,
            &vault.vault.header,
        )
        .await
    });
    let lock = async {
        backup.asked.notified().await;
        session.lock().await;
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(check, lock) })
            .await
            .expect("the check must stop when the vault locks");

    assert!(matches!(result, Err(AuthenticationError::SessionNotActive)));
}

/// The check of a backup can take long. If the vault is locked and opened again meanwhile, the user doesn't expect that
/// its storage still changes.
#[tokio::test(flavor = "multi_thread")]
async fn test_storage_is_not_changed_by_a_command_from_before_a_lock() {
    let vault = create_vault_on_disk(crate::auth::Tier::One).await;
    let store = vault.open_store().await;
    for (id, is_primary) in [("storage", true), ("backup", false)] {
        insert_destination_session(&store, &destination(id, is_primary))
            .await
            .unwrap();
    }
    drop(store);
    let handle = vault.session.vault().unwrap();
    vault.session.lock().await;
    let session = vault.unlock(TEST_PASSWORD, None).await.unwrap();

    let result =
        crate::ui::destination_commands::set_primary_destination("backup".to_owned(), true, handle)
            .await;

    assert!(
        matches!(result, Err(crate::ui::error::IpcError::VaultLocked(_))),
        "{result:?}"
    );
    let store = session.get_metadata_store().await.unwrap();
    let primary = crate::storage::cloud::destination_session::get_primary_destination(&store)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(primary.destination_id, "storage");
    drop(store);
    session.lock().await;
}
