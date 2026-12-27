//! Adds files of this device to the list of files that a pull has downloaded.
//!
//! An interrupted upload can leave tens of thousands of files that the list doesn't have. So they are all
//! added in one transaction, and the folders are only read once.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, Transaction, params};
use uuid::Uuid;

use crate::storage::error::StorageError;
use crate::storage::sqlcipher::{insert_epoch_blob_tx, insert_file_with_chunks_tx, insert_node_tx};
use crate::storage::types::{ChunkRecord, EpochBlobRecord, Node, NodeId, NodeType};

/// A file with blobs of its own.
pub(super) struct StandaloneFile {
    /// Full path from vault root, e.g. `["docs", "report.txt"]`.
    pub(super) path: Vec<String>,
    pub(super) node: Node,
    pub(super) chunks: Vec<ChunkRecord>,
}

/// A small file that shares its blob with others.
pub(super) struct PackedFile {
    /// Full path from vault root, e.g. `["docs", "report.txt"]`.
    pub(super) path: Vec<String>,
    pub(super) node: Node,
    pub(super) chunk_index: u32,
    pub(super) byte_offset: u64,
    pub(super) byte_length: u64,
}

/// A blob with small files.
pub(super) struct PackedBlob {
    pub(super) epoch_blob: EpochBlobRecord,
    pub(super) files: Vec<PackedFile>,
}

/// The files that must be added to the list from the cloud.
pub(super) struct MissingFiles {
    pub(super) standalone: Vec<StandaloneFile>,
    pub(super) packed: Vec<PackedBlob>,
}

impl MissingFiles {
    /// Adds the files to the list with the top folder `root_id`, and returns the names that had to be
    /// changed.
    pub(super) fn add_to(
        &self,
        tx: &Transaction<'_>,
        root_id: NodeId,
    ) -> Result<Vec<String>, StorageError> {
        let mut folders = Folders::read(tx)?;

        for file in &self.standalone {
            if is_listed(tx, file.node.node_id)? {
                continue;
            }
            let node = folders.place(root_id, &file.path, &file.node)?;
            insert_file_with_chunks_tx(tx, &node, &file.chunks)?;
        }

        for blob in &self.packed {
            let mut extents = Vec::new();
            for file in &blob.files {
                // A key change sends the list before small files are packed. Another device may have packed
                // this one since, or its contents are still in the list itself.
                if is_listed(tx, file.node.node_id)? {
                    continue;
                }
                let node = folders.place(root_id, &file.path, &file.node)?;
                insert_node_tx(tx, &node)?;
                extents.push((
                    *file.node.node_id.as_uuid(),
                    file.chunk_index,
                    file.byte_offset,
                    file.byte_length,
                ));
            }
            if !extents.is_empty() {
                insert_epoch_blob_tx(tx, &blob.epoch_blob, &extents)?;
            }
        }

        Ok(folders.renamed)
    }
}

/// Finds the folder and the name that a file gets on the list.
struct Folders<'a> {
    tx: &'a Transaction<'a>,
    /// The files and folders in each folder, by name.
    contents: HashMap<NodeId, HashMap<String, (NodeId, NodeType)>>,
    renamed: Vec<String>,
}

impl<'a> Folders<'a> {
    fn read(tx: &'a Transaction<'a>) -> Result<Self, StorageError> {
        let mut folders = Self {
            tx,
            contents: HashMap::new(),
            renamed: Vec::new(),
        };
        // Folders come last: if a file has the same name, the folder is the one to find.
        let mut statement = tx
            .prepare(
                "SELECT parent_id, name, node_id, node_type FROM nodes
                 WHERE parent_id IS NOT NULL AND node_id IS NOT NULL
                 ORDER BY node_type = 'directory'",
            )
            .map_err(StorageError::from_rusqlite)?;
        let mut rows = statement.query([]).map_err(StorageError::from_rusqlite)?;
        while let Some(row) = rows.next().map_err(StorageError::from_rusqlite)? {
            let text = |column| -> Result<String, StorageError> {
                row.get(column).map_err(StorageError::from_rusqlite)
            };
            let node_type = text(3)?
                .parse()
                .map_err(|_| StorageError::Database("invalid node_type".to_owned()))?;
            let node = (parse_node_id(&text(2)?)?, node_type);
            let parent_id = parse_node_id(&text(0)?)?;
            folders.contents_of(parent_id).insert(text(1)?, node);
        }
        Ok(folders)
    }

    /// Returns `node` with the folder and the name that it gets, where `path` is wanted. Creates folders
    /// that are missing.
    fn place(
        &mut self,
        root_id: NodeId,
        path: &[String],
        node: &Node,
    ) -> Result<Node, StorageError> {
        let mut parent_id = root_id;
        for folder in &path[..path.len().saturating_sub(1)] {
            parent_id = self.find_or_create(parent_id, folder)?;
        }
        let siblings = self.contents_of(parent_id);
        let mut name = node.name.clone();
        while siblings.contains_key(&name) {
            name = conflict_name(&name);
        }
        siblings.insert(name.clone(), (node.node_id, node.node_type));
        if name != node.name {
            self.renamed.push(name.clone());
        }
        Ok(Node {
            parent_id: Some(parent_id),
            name,
            ..node.clone()
        })
    }

    /// Returns the folder with this name, and creates it if it is missing. If a file has the name, the
    /// folder gets another one.
    fn find_or_create(
        &mut self,
        parent_id: NodeId,
        wanted_name: &str,
    ) -> Result<NodeId, StorageError> {
        let siblings = self.contents_of(parent_id);
        let mut name = wanted_name.to_owned();
        while let Some((node_id, node_type)) = siblings.get(&name) {
            if *node_type == NodeType::Directory {
                return Ok(*node_id);
            }
            name = conflict_name(&name);
        }
        let folder = new_folder(parent_id, name.clone());
        siblings.insert(name.clone(), (folder.node_id, folder.node_type));
        insert_node_tx(self.tx, &folder)?;
        if name != wanted_name {
            self.renamed.push(name);
        }
        Ok(folder.node_id)
    }

    fn contents_of(&mut self, folder_id: NodeId) -> &mut HashMap<String, (NodeId, NodeType)> {
        self.contents.entry(folder_id).or_default()
    }
}

fn parse_node_id(text: &str) -> Result<NodeId, StorageError> {
    Uuid::parse_str(text)
        .map(NodeId::new)
        .map_err(|_| StorageError::Database("invalid node_id".to_owned()))
}

fn is_listed(tx: &Transaction<'_>, node_id: NodeId) -> Result<bool, StorageError> {
    tx.query_row(
        "SELECT 1 FROM nodes WHERE node_id = ?1",
        params![node_id.to_string()],
        |_| Ok(()),
    )
    .optional()
    .map(|row| row.is_some())
    .map_err(StorageError::from_rusqlite)
}

fn new_folder(parent_id: NodeId, name: String) -> Node {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    Node {
        node_id: NodeId::new(Uuid::new_v4()),
        parent_id: Some(parent_id),
        node_type: NodeType::Directory,
        name,
        created_at: now,
        modified_at: now,
        size_bytes: 0,
        file_key_wrapped: None,
    }
}

/// Appends `" (conflicted copy)"` before the extension, or at the end when no
/// extension is present.
pub(crate) fn conflict_name(original: &str) -> String {
    match original.rfind('.') {
        Some(dot) => format!("{} (conflicted copy){}", &original[..dot], &original[dot..]),
        None => format!("{original} (conflicted copy)"),
    }
}
