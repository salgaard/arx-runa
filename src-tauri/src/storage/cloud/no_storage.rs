//! What a vault has instead of a connection when it has no storage.

use std::collections::HashMap;
use std::path::Path;

use async_trait::async_trait;

use super::{CloudTransport, CloudTransportError};

/// `is_configured()` is `false`, and everything else fails.
pub(crate) struct NoStorage;

fn no_storage<T>() -> Result<T, CloudTransportError> {
    Err(CloudTransportError::Other(
        "the vault has no storage".into(),
    ))
}

#[async_trait]
impl CloudTransport for NoStorage {
    async fn upload_blob(&self, _: &Path, _: &str) -> Result<(), CloudTransportError> {
        no_storage()
    }

    async fn download_blob(&self, _: &str, _: &Path, _: u64) -> Result<(), CloudTransportError> {
        no_storage()
    }

    async fn delete_for_good(&self, _: &str) -> Result<(), CloudTransportError> {
        no_storage()
    }

    async fn move_to_trash(&self, _: &str) -> Result<(), CloudTransportError> {
        no_storage()
    }

    async fn look_up(
        &self,
        _: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        no_storage()
    }

    async fn list_blobs(&self, _: &str) -> Result<Vec<String>, CloudTransportError> {
        no_storage()
    }

    fn is_configured(&self) -> bool {
        false
    }
}
