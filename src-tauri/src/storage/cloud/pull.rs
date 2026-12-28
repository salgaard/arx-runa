//! Completes the list of files that a pull has downloaded, before it takes the place of the list on this
//! device.
//!
//! The list from the cloud can miss files that this device has: files that wait to be uploaded, files
//! from an upload that was interrupted, and files whose list was replaced by another device that synced
//! at the same moment. They must be added, because no other list has them.
//!
//! A file that was deleted on another device isn't on the list either, and must stay deleted. The history of
//! the list shows that (see [`crate::storage::list_history`]), so every other file is new to it. In doubt, a
//! file is kept: only the list has the key to its contents.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Transaction, params};
use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::CloudTransport;
use super::folder_check::{ManifestContents, check_folder_before_writing, note_fetched_copy};
use super::key_upload::{FetchedManifest, download_manifest_to_pull};
use super::missing_files::{MissingFiles, PackedBlob, PackedFile, StandaloneFile};
use super::sync::{SyncError, remove_file_if_present};
use super::vault_header::VaultHeader;
use crate::crypto::{KeyEncryptionKey, ManifestKey, SqlcipherKey, VaultId};
use crate::platform::files_in_use::rename_when_closed;
use crate::storage::error::StorageError;
use crate::storage::list_history::add_list_history;
use crate::storage::metadata_store::MetadataStore;
use crate::storage::pipeline::read_chunk_size_bytes;
use crate::storage::sqlcipher::SqlCipherMetadataStore;
use crate::storage::types::{Node, NodeId};
use crate::storage::vault_ops::{flush_epoch_buffer, get_or_create_root};

/// Name of the downloaded list in the staging folder, until it replaces the vault's database.
const PULLED_DATABASE: &str = "probe-reconcile.db";
/// How long a pull waits for other programs that have the vault's database open.
const REPLACEMENT_TIME_LIMIT: Duration = Duration::from_secs(34);
const PAUSE_BETWEEN_ATTEMPTS: Duration = Duration::from_millis(250);
/// More than any queue of deletions has.
const ALL_DELETIONS: usize = u32::MAX as usize;

/// Returns where a pull puts the list of files that it downloads.
pub(crate) fn pulled_database_path(staging_dir: &Path) -> PathBuf {
    staging_dir.join(PULLED_DATABASE)
}

/// Removes the list of files that a pull has downloaded, if there is one.
///
/// Also removes what SQLite leaves next to it when the app is stopped. It would play an old journal back
/// into the next list at the same place.
pub(crate) async fn remove_pulled_database(staging_dir: &Path) -> Result<(), std::io::Error> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        remove_file_if_present(&staging_dir.join(format!("{PULLED_DATABASE}{suffix}"))).await?;
    }
    Ok(())
}

/// Like [`remove_pulled_database`], when something else has failed already. The next time that the vault is
/// opened tries again.
pub(crate) async fn discard_pulled_database(staging_dir: &Path) {
    if let Err(error) = remove_pulled_database(staging_dir).await {
        tracing::warn!(?error, "could not remove the downloaded list of files");
    }
}

/// Puts the downloaded list in the place of the vault's database, which must be closed.
///
/// On Windows, other programs such as a virus scanner can have the file open. Then this tries again for half
/// a minute, or until `must_stop`.
pub(crate) async fn replace_database(
    vault_db_path: &Path,
    staging_dir: &Path,
    must_stop: impl Fn() -> bool,
) -> Result<(), std::io::Error> {
    // What a killed app has left. SQLite would play it back into the new database.
    let _ = tokio::fs::remove_file(vault_db_path.with_extension("db-wal")).await;
    let _ = tokio::fs::remove_file(vault_db_path.with_extension("db-shm")).await;

    let pulled = pulled_database_path(staging_dir);
    let rename = || tokio::fs::rename(&pulled, vault_db_path);
    match retry_while_in_use(rename, must_stop).await {
        Err(error) if !is_in_use(&error) => {
            tokio::fs::copy(&pulled, vault_db_path).await?;
            let _ = tokio::fs::remove_file(&pulled).await;
            Ok(())
        }
        result => result,
    }
}

async fn retry_while_in_use<Attempt>(
    mut attempt: impl FnMut() -> Attempt,
    must_stop: impl Fn() -> bool,
) -> Result<(), std::io::Error>
where
    Attempt: Future<Output = Result<(), std::io::Error>>,
{
    let give_up_at = Instant::now() + REPLACEMENT_TIME_LIMIT;
    loop {
        match attempt().await {
            Err(error) if is_in_use(&error) && Instant::now() < give_up_at && !must_stop() => {
                tokio::time::sleep(PAUSE_BETWEEN_ATTEMPTS).await;
            }
            result => return result,
        }
    }
}

/// Returns whether Windows refused something because another program has the file open
/// (`ERROR_SHARING_VIOLATION`).
fn is_in_use(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(32)
}

/// Opens the vault's own database again, when it couldn't be replaced with the downloaded one.
///
/// # Errors
///
/// If the database is damaged. Then the downloaded one is kept, because it is the only list with all files.
pub(crate) async fn reopen_after_failed_replacement(
    vault_db_path: &Path,
    sqlcipher_key: &[u8; 32],
    staging_dir: &Path,
) -> Result<SqlCipherMetadataStore, StorageError> {
    let store = SqlCipherMetadataStore::open(vault_db_path, sqlcipher_key).await?;
    discard_pulled_database(staging_dir).await;
    Ok(store)
}

/// Adds the files that only this device has to the database in [`pulled_database_path`], which has just been
/// downloaded from the cloud. After that, it can replace the database of the vault.
///
/// Returns the names of the files and folders that got another name, because the cloud has one with the
/// same name.
///
/// # Errors
///
/// The database of the vault isn't changed, so nothing is lost if this fails. The downloaded one must be
/// removed then, see [`discard_pulled_database`].
pub(crate) async fn complete_pulled_database(
    fetched: &FetchedManifest,
    local_store: &SqlCipherMetadataStore,
    sqlcipher_key: &[u8; 32],
    staging_dir: &Path,
) -> Result<Vec<String>, StorageError> {
    let pulled_store =
        SqlCipherMetadataStore::open(&pulled_database_path(staging_dir), sqlcipher_key).await?;
    note_fetched_copy(&pulled_store, fetched).await;
    let own_history = local_store.list_history().await?;
    let own_deletions = local_store.list_pending_deletions(ALL_DELETIONS).await?;
    let missing = find_missing_files(local_store, &pulled_store).await?;
    let root_id = NodeId::new(get_or_create_root(&pulled_store).await?);
    pulled_store
        .with_connection_blocking(move |conn| {
            let tx = conn.transaction().map_err(StorageError::from_rusqlite)?;
            let renamed = missing.add_to(&tx, root_id)?;
            add_list_history(&tx, &own_history)?;
            replace_queued_deletions(&tx, &own_deletions)?;
            tx.commit().map_err(StorageError::from_rusqlite)?;
            Ok(renamed)
        })
        .await
}

/// Takes over the list of files in the storage in a vault that isn't open, if another device has synced
/// since this one did. Files that only this device has are kept, as in every pull.
///
/// # Errors
///
/// The database is as it was.
pub(crate) async fn take_over_newer_list(
    vault_db_path: &Path,
    staging_dir: &Path,
    vault_header: &VaultHeader,
    key_encryption_key: &KeyEncryptionKey,
    manifest_key: &ManifestKey,
    sqlcipher_key: &SqlcipherKey,
    cloud_transport: &dyn CloudTransport,
) -> Result<(), SyncError> {
    let sqlcipher_key_bytes = Zeroizing::new(sqlcipher_key.with_exposed(|bytes| *bytes));
    let store = SqlCipherMetadataStore::open(vault_db_path, &sqlcipher_key_bytes).await?;
    let stored_copy = check_folder_before_writing(
        cloud_transport,
        staging_dir,
        vault_header,
        &store,
        manifest_key,
        sqlcipher_key,
    )
    .await?;
    if !matches!(stored_copy.manifest, ManifestContents::Newer(_)) {
        return Ok(());
    }

    // One from a pull that was stopped halfway.
    remove_pulled_database(staging_dir).await?;
    let taken_over = async {
        // A pull only brings along files that have blobs.
        let chunk_size_bytes = read_chunk_size_bytes(&store).await?;
        let pending = staging_dir.join("pending");
        flush_epoch_buffer(&store, key_encryption_key, &pending, chunk_size_bytes, None).await?;
        let vault_id = Uuid::parse_str(&vault_header.vault_id)
            .map(VaultId::from_uuid)
            .map_err(|_| StorageError::Database("invalid vault_id in vault header".to_owned()))?;
        let manifest_key_bytes = Zeroizing::new(manifest_key.with_exposed(|bytes| *bytes));
        let fetched = download_manifest_to_pull(
            &stored_copy,
            cloud_transport,
            staging_dir,
            &manifest_key_bytes,
            &vault_id,
            &vault_header.argon2_salt,
            &pulled_database_path(staging_dir),
            sqlcipher_key,
        )
        .await?;
        complete_pulled_database(&fetched, &store, &sqlcipher_key_bytes, staging_dir).await?;
        drop(store);
        // Never written over the old one, as in `replace_database`: if that stops halfway, both are gone.
        rename_when_closed(&pulled_database_path(staging_dir), vault_db_path).await?;
        Ok(())
    }
    .await;
    if taken_over.is_err() {
        discard_pulled_database(staging_dir).await;
    }
    taken_over
}

/// Gives the list the queue of deletions of this device, without the blobs of files that are on the list.
///
/// The list comes with the queue of the device that sent it, but that device deletes those blobs itself. Two
/// devices that take turns would otherwise pass the queue on, and try to delete the same blobs every time.
fn replace_queued_deletions(
    tx: &Transaction<'_>,
    blob_names: &[String],
) -> Result<(), StorageError> {
    tx.execute("DELETE FROM pending_deletions", [])
        .map_err(StorageError::from_rusqlite)?;
    let mut statement = tx
        .prepare(
            "INSERT OR IGNORE INTO pending_deletions (blob_name, queued_at)
             SELECT ?1, unixepoch()
             WHERE NOT EXISTS (SELECT 1 FROM chunks WHERE blob_name = ?1)
             AND NOT EXISTS (SELECT 1 FROM epoch_blobs WHERE blob_name = ?1)",
        )
        .map_err(StorageError::from_rusqlite)?;
    for blob_name in blob_names {
        statement
            .execute(params![blob_name])
            .map_err(StorageError::from_rusqlite)?;
    }
    Ok(())
}

/// Finds the files of this device that are new to `pulled_store`.
async fn find_missing_files(
    local_store: &SqlCipherMetadataStore,
    pulled_store: &SqlCipherMetadataStore,
) -> Result<MissingFiles, StorageError> {
    let listed = pulled_store.list_all_blob_names().await?;
    let history = pulled_store.list_history().await?;

    let mut seen = HashSet::new();
    let mut standalone = Vec::new();
    let mut packed = Vec::new();
    for blob_name in local_store.list_all_blob_names().await? {
        if listed.contains(&blob_name) {
            continue;
        }
        if let Some(chunk) = local_store.get_chunk_by_blob_name(&blob_name).await? {
            if history.has_deleted(chunk.node_id) || !seen.insert(chunk.node_id) {
                continue;
            }
            let node = local_store.get_node(*chunk.node_id.as_uuid()).await?;
            standalone.push(StandaloneFile {
                path: build_node_path(local_store, &node).await?,
                chunks: local_store.get_chunks(*chunk.node_id.as_uuid()).await?,
                node,
            });
        } else if let Some(epoch_blob) = local_store.get_epoch_blob_by_blob_name(&blob_name).await?
        {
            let mut files = read_packed_files(local_store, epoch_blob.epoch_blob_id).await?;
            files.retain(|file| !history.has_deleted(file.node.node_id));
            packed.push(PackedBlob { epoch_blob, files });
        }
    }
    Ok(MissingFiles { standalone, packed })
}

async fn read_packed_files(
    store: &SqlCipherMetadataStore,
    epoch_blob_id: Uuid,
) -> Result<Vec<PackedFile>, StorageError> {
    let mut files = Vec::new();
    for chunk in store.get_chunks_for_epoch_blob(epoch_blob_id).await? {
        let node = store.get_node(*chunk.node_id.as_uuid()).await?;
        files.push(PackedFile {
            path: build_node_path(store, &node).await?,
            node,
            chunk_index: chunk.chunk_index,
            byte_offset: chunk.byte_offset.unwrap_or(0),
            byte_length: chunk.byte_length.unwrap_or(0),
        });
    }
    Ok(files)
}

/// Walks up the node tree to build the path from the vault root.
///
/// Returns path components not including the invisible root node name, e.g.
/// `["docs", "report.txt"]` for a file inside a `docs/` directory.
async fn build_node_path(
    store: &SqlCipherMetadataStore,
    node: &Node,
) -> Result<Vec<String>, StorageError> {
    let mut path = vec![node.name.clone()];
    let mut parent_id = node.parent_id;
    while let Some(id) = parent_id {
        let parent = store.get_node(*id.as_uuid()).await?;
        if parent.parent_id.is_none() {
            break; // reached root; root name is not a user-visible path component
        }
        path.push(parent.name.clone());
        parent_id = parent.parent_id;
    }
    path.reverse();
    Ok(path)
}

/// Small files that share a blob. The files with blobs of their own are tested in
/// `tests/scenarios_simultaneous_sync.rs`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::KeyEncryptionKey;
    use crate::storage::cloud::CloudTransport;
    use crate::storage::cloud::mock::MockCloudTransport;
    use crate::storage::cloud::sync::pending_blob_path;
    use crate::storage::vault_ops::{download_file_to_memory, flush_epoch_buffer, upload_file};

    const SQLCIPHER_KEY: [u8; 32] = [7; 32];
    const CHUNK_SIZE: u64 = 131_072;

    /// A vault that packs small files, and the folder with the list from the cloud.
    struct Vault {
        store: SqlCipherMetadataStore,
        cloud: MockCloudTransport,
        /// Last, so the database is closed when the folder is removed.
        directory: tempfile::TempDir,
    }

    impl Vault {
        async fn create() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let database = directory.path().join("vault.db");
            let vault_id = Uuid::new_v4();
            let store = SqlCipherMetadataStore::create(
                &database,
                &SQLCIPHER_KEY,
                vault_id,
                CHUNK_SIZE,
                true,
            )
            .await
            .unwrap();
            for folder in ["pending", "cache"] {
                std::fs::create_dir(directory.path().join(folder)).unwrap();
            }
            Self {
                directory,
                store,
                cloud: MockCloudTransport::new(),
            }
        }

        fn key() -> KeyEncryptionKey {
            KeyEncryptionKey::from_bytes([8; 32])
        }

        async fn add_file(&self, name: &str) -> Uuid {
            let source = self.directory.path().join("source");
            std::fs::write(&source, name).unwrap();
            let node_id = Uuid::new_v4();
            let root = get_or_create_root(&self.store).await.unwrap();
            upload_file(
                &source,
                node_id,
                Some(root),
                name,
                0,
                0,
                &self.store,
                &Self::key(),
                &self.directory.path().join("pending"),
                None,
            )
            .await
            .unwrap();
            node_id
        }

        async fn pack(&self, store: &SqlCipherMetadataStore) {
            let pending = self.directory.path().join("pending");
            flush_epoch_buffer(store, &Self::key(), &pending, CHUNK_SIZE, None)
                .await
                .unwrap();
        }

        /// Uploads the blobs that wait, as a sync does.
        async fn upload_blobs(&self) {
            for blob_name in self.store.list_all_blob_names().await.unwrap() {
                let path = pending_blob_path(self.directory.path(), &blob_name);
                if path.exists() {
                    let remote_path = super::super::backup::blob_remote_path(&blob_name);
                    self.cloud.upload_blob(&path, &remote_path).await.unwrap();
                    std::fs::remove_file(path).unwrap();
                }
            }
        }

        fn pulled_path(&self) -> std::path::PathBuf {
            pulled_database_path(self.directory.path())
        }

        /// Makes the current list the one in the cloud, and opens that as another device does.
        async fn send_list(&self) -> SqlCipherMetadataStore {
            std::fs::copy(self.directory.path().join("vault.db"), self.pulled_path()).unwrap();
            self.open_pulled().await
        }

        async fn open_pulled(&self) -> SqlCipherMetadataStore {
            SqlCipherMetadataStore::open(&self.pulled_path(), &SQLCIPHER_KEY)
                .await
                .unwrap()
        }

        /// Completes the list from the cloud, and returns the names of its files after opening each.
        async fn pull(&self) -> Vec<String> {
            let staging = self.directory.path();
            let fetched = FetchedManifest::Usual {
                checksum: "checksum".to_owned(),
            };
            complete_pulled_database(&fetched, &self.store, &SQLCIPHER_KEY, staging)
                .await
                .unwrap();
            let pulled = self.open_pulled().await;
            // Another sync must be possible.
            self.pack(&pulled).await;
            let mut names = Vec::new();
            let root = get_or_create_root(&pulled).await.unwrap();
            for node in pulled.list_children(root).await.unwrap() {
                let node_id = *node.node_id.as_uuid();
                super::super::sync::fetch_missing_file_blobs(
                    node_id,
                    &pulled,
                    staging,
                    &self.cloud,
                    None,
                )
                .await
                .unwrap();
                let contents =
                    download_file_to_memory(node_id, &pulled, &Self::key(), staging, None)
                        .await
                        .unwrap();
                assert_eq!(contents.as_slice(), node.name.as_bytes());
                names.push(node.name);
            }
            names
        }
    }

    #[tokio::test]
    async fn test_packed_files_that_are_uploaded_but_not_listed_are_added() {
        let vault = Vault::create().await;
        vault.add_file("listed").await;
        vault.pack(&vault.store).await;
        vault.upload_blobs().await;
        drop(vault.send_list().await);
        vault.add_file("one").await;
        vault.add_file("two").await;
        vault.pack(&vault.store).await;
        vault.upload_blobs().await;
        vault.add_file("waiting").await;
        vault.pack(&vault.store).await;

        assert_eq!(vault.pull().await, ["listed", "one", "two", "waiting"]);
    }

    /// The blob stays in the cloud for the other file, so it doesn't show the deletion.
    #[tokio::test]
    async fn test_packed_file_that_was_deleted_on_another_device_stays_deleted() {
        let vault = Vault::create().await;
        let deleted = vault.add_file("deleted").await;
        vault.add_file("kept").await;
        vault.pack(&vault.store).await;
        vault.upload_blobs().await;
        let pulled = vault.send_list().await;
        pulled.delete_node(deleted).await.unwrap();
        drop(pulled);

        assert_eq!(vault.pull().await, ["kept"]);
    }

    /// A lock waits for the replacement, and must not have to wait until the other program is done.
    #[tokio::test(start_paused = true)]
    async fn test_retry_while_in_use_stops_when_the_file_is_free_or_the_vault_must_lock() {
        let in_use = || std::io::Error::from_raw_os_error(32);
        for (free_after, locks_after, expected_attempts) in
            [(3, u32::MAX, 3), (u32::MAX, 2, 2), (1, 0, 1)]
        {
            let attempts = std::cell::Cell::new(0);
            let attempt = || {
                attempts.set(attempts.get() + 1);
                let is_free = attempts.get() >= free_after;
                std::future::ready(if is_free { Ok(()) } else { Err(in_use()) })
            };

            let result = retry_while_in_use(attempt, || attempts.get() >= locks_after).await;

            assert_eq!(result.is_ok(), attempts.get() >= free_after);
            assert_eq!(attempts.get(), expected_attempts);
        }
        let started = Instant::now();
        let result = retry_while_in_use(|| std::future::ready(Err(in_use())), || false).await;
        assert!(is_in_use(&result.unwrap_err()));
        assert!(started.elapsed() < Duration::from_secs(35));
    }

    #[tokio::test]
    async fn test_reopen_after_failed_replacement_keeps_the_download_if_the_vault_is_damaged() {
        let vault = Vault::create().await;
        let vault_db_path = vault.directory.path().join("vault.db");
        let reopen = || {
            reopen_after_failed_replacement(&vault_db_path, &SQLCIPHER_KEY, vault.directory.path())
        };
        drop(vault.send_list().await);
        assert!(reopen().await.is_ok());
        assert!(!vault.pulled_path().exists());

        drop(vault.send_list().await);
        std::fs::write(&vault_db_path, b"half a copy").unwrap();
        assert!(reopen().await.is_err());
        assert!(vault.pulled_path().exists());
    }

    /// Another device can still have a file that was added and deleted here, if its list was replaced before
    /// the deletion was sent.
    #[tokio::test]
    async fn test_deletions_that_the_list_does_not_know_are_added_to_it() {
        let vault = Vault::create().await;
        drop(vault.send_list().await);
        let deleted = vault.add_file("deleted").await;
        vault.store.delete_node(deleted).await.unwrap();

        assert!(vault.pull().await.is_empty());

        let history = vault.open_pulled().await.list_history().await.unwrap();
        assert!(history.has_deleted(NodeId::new(deleted)));
    }

    /// The blobs of deleted files must still leave the cloud, but not those of files that are on the list.
    #[tokio::test]
    async fn test_blobs_that_must_leave_the_cloud_stay_in_the_queue() {
        let vault = Vault::create().await;
        let listed = vault.add_file("listed").await;
        vault.pack(&vault.store).await;
        drop(vault.send_list().await);
        let deleted = vault.add_file("deleted").await;
        vault.pack(&vault.store).await;
        vault.upload_blobs().await;
        for file in [listed, deleted] {
            vault.store.delete_node(file).await.unwrap();
        }
        let mut queue = vault.store.list_pending_deletions(10).await.unwrap();
        assert_eq!(queue.len(), 2);

        assert_eq!(vault.pull().await, ["listed"]);

        let pulled = vault.open_pulled().await;
        let listed_blobs = pulled.list_all_blob_names().await.unwrap();
        queue.retain(|blob_name| !listed_blobs.contains(blob_name));
        assert_eq!(queue.len(), 1);
        assert_eq!(pulled.list_pending_deletions(10).await.unwrap(), queue);
    }

    /// A device sends its list before it deletes the blobs, so the list still has the queue. Two devices that
    /// take turns would otherwise pass it on, and try to delete the same blobs at every sync.
    #[tokio::test]
    async fn test_queue_of_the_device_that_sent_the_list_is_left_to_it() {
        let vault = Vault::create().await;
        let pulled = vault.send_list().await;
        let queue_a_blob = |conn: &mut rusqlite::Connection| {
            conn.execute_batch("INSERT INTO pending_deletions VALUES ('blob', 0)")
                .map_err(StorageError::from_rusqlite)
        };
        pulled.with_connection_blocking(queue_a_blob).await.unwrap();
        drop(pulled);

        vault.pull().await;

        let queue = vault.open_pulled().await.list_pending_deletions(10).await;
        assert!(queue.unwrap().is_empty());
    }

    /// A key change can send the list before the files are packed. Then the list has their contents.
    #[tokio::test]
    async fn test_packed_file_that_the_list_has_already_is_not_added_twice() {
        let vault = Vault::create().await;
        vault.add_file("listed").await;
        drop(vault.send_list().await);
        vault.add_file("new").await;
        vault.pack(&vault.store).await;

        assert_eq!(vault.pull().await, ["listed", "new"]);
    }
}
