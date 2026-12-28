//! Remembers what happened to a list of files: which syncs it includes, and what was deleted from it.
//!
//! The devices of a vault share one list in the cloud, and nothing locks it. The history shows a device two
//! things about the list that it finds there:
//!
//! - **Has another device synced?** Every sync gets a random ID. A list with a sync that this device doesn't
//!   know is from another device. `snapshot_counter` can't show that, because two devices that sync at the
//!   same moment get the same number.
//! - **Was a file deleted?** A file that isn't on the list can be deleted there, or be new to it. It was
//!   deleted if the list says so. What is in the cloud can't show that: a storage can keep deleted files, and
//!   doesn't always show new ones at once.
//!
//! When two lists are merged, so are their histories. They hold random IDs and nothing else, and are never
//! emptied, because a device can stay away for years.

use std::collections::HashSet;

use rusqlite::{Connection, Transaction, params};
use uuid::Uuid;

use crate::storage::error::StorageError;
use crate::storage::sqlcipher::SqlCipherMetadataStore;
use crate::storage::types::NodeId;

/// What happened to a list of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListHistory {
    syncs: HashSet<String>,
    deleted_nodes: HashSet<String>,
}

impl ListHistory {
    /// Returns whether this list includes every sync of the other one.
    pub(crate) fn includes(&self, other: &Self) -> bool {
        other.syncs.is_subset(&self.syncs)
    }

    /// Returns whether the file or folder was deleted from the list.
    pub(crate) fn has_deleted(&self, node_id: NodeId) -> bool {
        self.deleted_nodes.contains(&node_id.to_string())
    }
}

/// Reads the history of the list in this database. Returns `None` if it is from version 0.1.10 or older.
pub(crate) fn read_list_history(conn: &Connection) -> Result<Option<ListHistory>, StorageError> {
    let has_history: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'syncs')",
            [],
            |row| row.get(0),
        )
        .map_err(StorageError::from_rusqlite)?;
    if !has_history {
        return Ok(None);
    }
    Ok(Some(ListHistory {
        syncs: read_ids(conn, "SELECT sync_id FROM syncs")?,
        deleted_nodes: read_ids(conn, "SELECT node_id FROM deleted_nodes")?,
    }))
}

/// Gives the list the ID of a new sync.
///
/// The ID stays if the sync fails: the list can have arrived although the answer was lost.
pub(crate) fn add_sync(tx: &Transaction<'_>) -> Result<(), StorageError> {
    let sync_id = Uuid::new_v4().hyphenated().to_string();
    tx.execute("INSERT INTO syncs (sync_id) VALUES (?1)", params![sync_id])
        .map_err(StorageError::from_rusqlite)?;
    Ok(())
}

/// Adds the history of another list whose files were merged into this one. What is on this list doesn't
/// count as deleted.
pub(crate) fn add_list_history(
    tx: &Transaction<'_>,
    other: &ListHistory,
) -> Result<(), StorageError> {
    add_ids(
        tx,
        "INSERT OR IGNORE INTO syncs (sync_id) VALUES (?1)",
        &other.syncs,
    )?;
    add_ids(
        tx,
        "INSERT OR IGNORE INTO deleted_nodes (node_id)
         SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM nodes WHERE node_id = ?1)",
        &other.deleted_nodes,
    )
}

impl SqlCipherMetadataStore {
    /// Returns what happened to the list of files.
    pub(crate) async fn list_history(&self) -> Result<ListHistory, StorageError> {
        self.with_connection_blocking(|conn| {
            read_list_history(conn)?.ok_or_else(|| {
                StorageError::Database("the list of files has no history".to_owned())
            })
        })
        .await
    }
}

fn read_ids(conn: &Connection, query: &str) -> Result<HashSet<String>, StorageError> {
    let mut statement = conn.prepare(query).map_err(StorageError::from_rusqlite)?;
    statement
        .query_map([], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(StorageError::from_rusqlite)
}

fn add_ids(tx: &Transaction<'_>, query: &str, ids: &HashSet<String>) -> Result<(), StorageError> {
    let mut statement = tx.prepare(query).map_err(StorageError::from_rusqlite)?;
    for id in ids {
        statement
            .execute(params![id])
            .map_err(StorageError::from_rusqlite)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::metadata_store::MetadataStore;
    use crate::storage::types::{Node, NodeType};

    const KEY: [u8; 32] = [3; 32];

    struct TestList {
        store: SqlCipherMetadataStore,
        /// Last, so the database is closed when the folder is removed.
        directory: tempfile::TempDir,
    }

    impl TestList {
        async fn create() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("vault.db");
            let store =
                SqlCipherMetadataStore::create(&path, &KEY, Uuid::new_v4(), 4_194_304, false)
                    .await
                    .unwrap();
            Self { directory, store }
        }

        async fn add(&self, parent_id: Option<NodeId>, node_type: NodeType) -> NodeId {
            let node = Node {
                node_id: NodeId::new(Uuid::new_v4()),
                parent_id,
                file_key_wrapped: (node_type == NodeType::File).then_some([1; 72]),
                node_type,
                name: "name".to_owned(),
                created_at: 0,
                modified_at: 0,
                size_bytes: 0,
            };
            self.store.insert_node(&node).await.unwrap();
            node.node_id
        }

        async fn delete(&self, node_id: NodeId) {
            self.store.delete_node(*node_id.as_uuid()).await.unwrap();
        }

        async fn execute(&self, sql: &'static str) {
            let result = self
                .store
                .with_connection_blocking(|conn| {
                    conn.execute_batch(sql).map_err(StorageError::from_rusqlite)
                })
                .await;
            result.unwrap();
        }

        async fn history(&self) -> ListHistory {
            self.store.list_history().await.unwrap()
        }

        async fn add_history_of(&self, other: &Self) {
            let history = other.history().await;
            let result = self
                .store
                .with_connection_blocking(move |conn| {
                    let tx = conn.transaction().map_err(StorageError::from_rusqlite)?;
                    add_list_history(&tx, &history)?;
                    tx.commit().map_err(StorageError::from_rusqlite)
                })
                .await;
            result.unwrap();
        }
    }

    #[tokio::test]
    async fn test_includes_finds_a_sync_that_the_other_list_does_not_have() {
        let [first, second] = [TestList::create().await, TestList::create().await];
        assert!(first.history().await.includes(&second.history().await));
        for list in [&first, &second] {
            list.store.increment_snapshot_counter().await.unwrap();
        }
        assert!(!first.history().await.includes(&second.history().await));

        first.add_history_of(&second).await;

        assert!(first.history().await.includes(&second.history().await));
        assert!(!second.history().await.includes(&first.history().await));
    }

    #[tokio::test]
    async fn test_history_has_everything_in_a_deleted_folder() {
        let list = TestList::create().await;
        let folder = list.add(None, NodeType::Directory).await;
        let inner_folder = list.add(Some(folder), NodeType::Directory).await;
        let file = list.add(Some(inner_folder), NodeType::File).await;
        let kept = list.add(None, NodeType::Directory).await;

        list.delete(folder).await;

        let history = list.history().await;
        let deleted = [folder, inner_folder, file, kept].map(|node| history.has_deleted(node));
        assert_eq!(deleted, [true, true, true, false]);
    }

    #[tokio::test]
    async fn test_add_list_history_leaves_out_what_is_on_the_list() {
        let [first, second] = [TestList::create().await, TestList::create().await];
        let listed = first.add(None, NodeType::Directory).await;
        let missing = first.add(None, NodeType::Directory).await;
        let node = first.store.get_node(*listed.as_uuid()).await.unwrap();
        second.store.insert_node(&node).await.unwrap();
        first.delete(listed).await;
        first.delete(missing).await;

        second.add_history_of(&first).await;

        let history = second.history().await;
        assert!(history.has_deleted(missing) && !history.has_deleted(listed));
    }

    /// A vault from version 0.1.10 gets a history when it is opened, also if it has a damaged row without an
    /// ID.
    #[tokio::test]
    async fn test_open_starts_the_history_of_an_older_vault() {
        let list = TestList::create().await;
        list.execute(
            "DROP TRIGGER record_deletion; DROP TABLE deleted_nodes; DROP TABLE syncs;
             UPDATE manifest_meta SET value = '10' WHERE key = 'schema_version';
             INSERT INTO nodes VALUES (NULL, NULL, 'directory', 'damaged', 0, 0, 0, NULL);",
        )
        .await;
        let history = list
            .store
            .with_connection_blocking(|conn| read_list_history(conn));
        assert_eq!(history.await.unwrap(), None);

        let path = list.directory.path().join("vault.db");
        let store = SqlCipherMetadataStore::open(&path, &KEY).await.unwrap();
        let list = TestList { store, ..list };

        let version = list.store.get_meta("schema_version").await.unwrap();
        assert_eq!(version.as_deref(), Some("11"));
        list.execute("DELETE FROM nodes WHERE node_id IS NULL")
            .await;
        let history = list.history().await;
        assert!(history.syncs.is_empty() && history.deleted_nodes.is_empty());
    }
}
