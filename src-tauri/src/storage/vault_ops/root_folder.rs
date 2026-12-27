use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::storage::error::StorageError;
use crate::storage::metadata_store::MetadataStore;
use crate::storage::types::{Node, NodeType};

/// Gets the root directory UUID, creating the root node and persisting `root_id`
/// in manifest meta if it does not yet exist.
pub async fn get_or_create_root(db: &dyn MetadataStore) -> Result<Uuid, StorageError> {
    if let Some(id) = db.get_meta("root_id").await? {
        return Uuid::parse_str(&id)
            .map_err(|_| StorageError::Database("root_id is not a valid UUID".into()));
    }
    let root_id = Uuid::new_v4();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let root_node = Node::new(
        root_id,
        None,
        NodeType::Directory,
        "root".to_owned(),
        now,
        now,
        0,
        None,
    );
    db.insert_node(&root_node).await?;
    db.set_meta("root_id", &root_id.hyphenated().to_string())
        .await?;
    Ok(root_id)
}
