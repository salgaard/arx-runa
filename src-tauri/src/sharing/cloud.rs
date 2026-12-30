//! Cloud-layer operations for creating and fetching file shares.
//!
//! This module implements the outgoing-share creation ceremony (`prepare_share`)
//! and the incoming-share fetch ceremony (`fetch_received_share_to_local`).
//! `prepare_share` performs HPKE encryption via [`create_share_package`] to
//! seal the file key for the recipient. Chunk blob data itself is never
//! decrypted — it is copied and uploaded opaquely.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{
    ChunkIndex, FileId, FileKey, KeyEncryptionKey, WrappedFileKey, encrypt_chunk,
    generate_file_key, unwrap_file_key, wrap_file_key,
};
use crate::sharing::error::SharingError;
use crate::sharing::packages::create_share_package;
use crate::sharing::received_remote::{DriveScope, ReceivedRemote, received_remote};
use crate::sharing::store::{FileShareSnapshot, ReceivedShare, ShareRecord, SharingStore};
use crate::sharing::types::ContactId;
use crate::storage::CloudTransport;
use crate::storage::cloud::connection::Connector;
use crate::storage::cloud::deletions::Deletions;
use crate::storage::cloud::folder_check::is_storage_emptied;
use crate::storage::cloud::{CloudTransportError, RcloneTransport};
use crate::storage::metadata_store::MetadataStore;
use crate::storage::pipeline::{LARGEST_BLOB_BYTES, Progress};
use crate::storage::staging::temporary_file;
use crate::storage::types::{ChunkRecord, NodeType};
use crate::storage::vault_ops::download_file_to_memory;

/// A share that is ready in the cloud, but not in the vault yet.
pub(crate) struct NewShare {
    record: ShareRecord,
    /// Only for the first share of a file, with the key that isn't wrapped yet.
    new_snapshot: Option<(FileShareSnapshot, FileKey)>,
    /// HPKE-sealed share package wire bytes to deliver to the recipient.
    pub wire_bytes: Vec<u8>,
}

impl NewShare {
    /// The share identifier assigned to the new share row.
    pub(crate) fn share_id(&self) -> &str {
        &self.record.share_id
    }

    /// Notes the share in the vault, with the key that the vault has now: it can be a new one since the share was
    /// prepared.
    pub(crate) async fn save(
        self,
        sharing_store: &dyn SharingStore,
        key_encryption_key: &KeyEncryptionKey,
    ) -> Result<(), SharingError> {
        let new_snapshot = match self.new_snapshot {
            Some((mut snapshot, share_file_key)) => {
                let share_file_id = Uuid::parse_str(&snapshot.share_file_id).map_err(|_| {
                    SharingError::Backend("snapshot share_file_id is not a UUID".to_owned())
                })?;
                let share_file_id = FileId::from_uuid(share_file_id);
                let wrapped = wrap_file_key(&share_file_key, &share_file_id, key_encryption_key)
                    .map_err(|_| SharingError::Backend("share file key wrap failed".to_owned()))?;
                snapshot.share_file_key_wrapped = *wrapped.as_bytes();
                Some(snapshot)
            }
            None => None,
        };
        sharing_store
            .insert_share(&self.record, new_snapshot.as_ref())
            .await
    }
}

/// Data parameters for a [`prepare_share`] call.
pub(crate) struct CreateShareRequest {
    /// The file to share.
    pub file_id: Uuid,
    /// The recipient contact.
    pub contact_id: ContactId,
    /// Optional Unix-second expiry for the share.
    pub expires_at: Option<i64>,
    /// Current time as Unix seconds (used for `created_at`).
    pub now_unix_seconds: i64,
}

/// Prepares an outgoing file share for a single recipient: everything in the cloud, and the package. Nothing is in
/// the vault before [`NewShare::save`]. If a lock comes in between, encrypted parts and a login are left in the cloud,
/// and nobody has the package that opens them.
///
/// If an active share already exists for this file, the existing `file_share_id` and its
/// re-encryption snapshot (key, share `file_id`, blob names) are reused and only the
/// per-recipient package is generated. Otherwise the file is decrypted from the vault —
/// regardless of whether it is stored standalone or packed into a cross-file epoch blob —
/// re-encrypted under a fresh share file key and a fresh share `file_id` into standalone
/// per-chunk blobs at `shared/<file_share_id>/<uuid>.blob`.
///
/// Re-encrypting (rather than copying vault blobs) is what preserves zero-knowledge: the
/// recipient only ever receives a key scoped to this single file, never a vault epoch-blob
/// key that could decrypt unrelated files sharing the same physical blob.
///
/// # Errors
/// [`SharingError::StorageEmptied`] if the vault was in its storage before, and nothing of it is there now.
pub(crate) async fn prepare_share(
    request: CreateShareRequest,
    metadata_store: &dyn MetadataStore,
    sharing_store: &dyn SharingStore,
    cloud: &dyn CloudTransport,
    key_encryption_key: &KeyEncryptionKey,
    staging_directory: &Path,
    progress: Progress<'_>,
) -> Result<NewShare, SharingError> {
    let CreateShareRequest {
        file_id,
        contact_id,
        expires_at,
        now_unix_seconds,
    } = request;
    let file_id_str = file_id.hyphenated().to_string();

    // The user is told then to delete the new folder that rclone makes. The share would go with it.
    let is_emptied = is_storage_emptied(cloud, metadata_store)
        .await
        .map_err(|error| SharingError::CloudOperation(error.to_string()))?;
    if is_emptied {
        return Err(SharingError::StorageEmptied);
    }

    let active_shares = sharing_store
        .list_active_shares_by_file(&file_id_str)
        .await?;

    // A share whose revocation was stopped is still active, but has no snapshot any more.
    let mut usable_snapshot = None;
    for share in &active_shares {
        usable_snapshot = sharing_store.get_file_share(&share.file_share_id).await?;
        if usable_snapshot.is_some() {
            break;
        }
    }

    let is_first = usable_snapshot.is_none();
    let (file_share_id, snapshot, share_file_key) = if let Some(snapshot) = usable_snapshot {
        let file_share_id = snapshot.file_share_id.clone();
        let share_file_uuid = Uuid::parse_str(&snapshot.share_file_id).map_err(|_| {
            SharingError::Backend("snapshot share_file_id is not a UUID".to_owned())
        })?;
        let share_file_key = unwrap_file_key(
            &WrappedFileKey::new(snapshot.share_file_key_wrapped),
            &FileId::from_uuid(share_file_uuid),
            key_encryption_key,
        )
        .map_err(|_| SharingError::Backend("share file key unwrap failed".to_owned()))?;
        (file_share_id, snapshot, share_file_key)
    } else {
        let file_share_id = Uuid::new_v4().hyphenated().to_string();
        let (snapshot, share_file_key) = build_new_file_share(
            file_id,
            &file_share_id,
            now_unix_seconds,
            metadata_store,
            cloud,
            key_encryption_key,
            staging_directory,
            progress,
        )
        .await?;
        (file_share_id, snapshot, share_file_key)
    };

    let cloud_path_prefix = format!("shared/{}/", file_share_id);

    let ttl_seconds: u32 = expires_at
        .map(|exp| {
            exp.saturating_sub(now_unix_seconds)
                .clamp(60, 7 * 24 * 3600) as u32
        })
        .unwrap_or(7 * 24 * 3600);

    let (cloud_endpoint, download_key_id, download_folder_id) = match cloud
        .generate_share_credentials(&cloud_path_prefix, ttl_seconds)
        .await
    {
        Ok(Some(mut creds)) => {
            creds["receipt_requested"] = serde_json::json!(true);
            let key_id = creds["key_id"]
                .as_str()
                .or_else(|| creds["permission_id"].as_str())
                .map(str::to_owned);
            let folder_id = creds["folder_id"].as_str().map(str::to_owned);
            (creds, key_id, folder_id)
        }
        Ok(None) => (
            serde_json::json!({ "path_prefix": cloud_path_prefix }),
            None,
            None,
        ),
        Err(CloudTransportError::SharingNotSupported(msg)) => {
            return Err(SharingError::NotSupported(msg));
        }
        Err(e) => {
            return Err(SharingError::CloudOperation(e.to_string()));
        }
    };

    let recipient_contact = sharing_store
        .get_contact(contact_id)
        .await
        .map_err(|_| SharingError::ContactNotFound)?;

    let wire = create_share_package(
        &recipient_contact.public_key,
        expires_at,
        cloud_endpoint,
        &snapshot,
        &share_file_key,
        sharing_store,
    )
    .await?;

    let share_id = Uuid::new_v4().hyphenated().to_string();

    let share_record = ShareRecord {
        share_id,
        file_id: file_id_str,
        contact_id,
        file_share_id: file_share_id.clone(),
        cloud_path: cloud_path_prefix.clone(),
        created_at: now_unix_seconds,
        expires_at,
        revoked_at: None,
        download_key_id: download_key_id.clone(),
        download_folder_id: download_folder_id.clone(),
        receipt_requested: true,
        receipt_received_at: None,
    };

    Ok(NewShare {
        record: share_record,
        new_snapshot: is_first.then_some((snapshot, share_file_key)),
        wire_bytes: wire,
    })
}

/// Builds a fresh re-encryption snapshot for a file that has not been shared yet.
///
/// Decrypts the file plaintext from the vault — transparently handling both standalone and
/// epoch-packed storage — then re-encrypts each chunk under a fresh share file key and a fresh
/// share `file_id`, uploading the standalone blobs to `shared/<file_share_id>/<uuid>.blob`.
/// Returns the persisted snapshot together with the unwrapped share key used to seal recipient
/// packages. On any upload failure, already-uploaded blobs are deleted before returning.
#[allow(clippy::too_many_arguments)]
async fn build_new_file_share(
    file_id: Uuid,
    file_share_id: &str,
    now_unix_seconds: i64,
    metadata_store: &dyn MetadataStore,
    cloud: &dyn CloudTransport,
    key_encryption_key: &KeyEncryptionKey,
    staging_directory: &Path,
    progress: Progress<'_>,
) -> Result<(FileShareSnapshot, FileKey), SharingError> {
    let node = metadata_store
        .get_node(file_id)
        .await
        .map_err(|_| SharingError::Backend("file not found".to_owned()))?;
    if node.node_type != NodeType::File {
        return Err(SharingError::Backend("node is not a file".to_owned()));
    }

    let chunks = metadata_store
        .get_chunks(file_id)
        .await
        .map_err(|e| SharingError::Backend(e.to_string()))?;

    let chunk_size_text = metadata_store
        .get_meta("chunk_size_bytes")
        .await
        .map_err(|_| SharingError::Backend("manifest meta lookup failed".to_owned()))?
        .ok_or_else(|| SharingError::Backend("chunk_size_bytes not set".to_owned()))?;
    let chunk_size: u32 = chunk_size_text
        .parse()
        .map_err(|_| SharingError::Backend("chunk_size_bytes is not a valid u32".to_owned()))?;

    ensure_vault_blobs_local(&chunks, cloud, staging_directory).await?;

    let plaintext = download_file_to_memory(
        file_id,
        metadata_store,
        key_encryption_key,
        staging_directory,
        progress,
    )
    .await
    .map_err(|e| SharingError::Backend(e.to_string()))?;

    if plaintext.is_empty() {
        // The receiver couldn't open it.
        return Err(SharingError::Backend(
            "an empty file can't be shared".to_owned(),
        ));
    }

    let file_size = plaintext.len() as u64;
    let share_file_key = generate_file_key();
    let share_file_uuid = Uuid::new_v4();
    let share_file_id = FileId::from_uuid(share_file_uuid);
    let chunk_size_usize = chunk_size as usize;
    let chunk_count = plaintext.len().div_ceil(chunk_size_usize);

    let mut chunk_uuids: Vec<String> = Vec::with_capacity(chunk_count);
    let mut uploaded_remote_paths: Vec<String> = Vec::new();

    for index in 0..chunk_count {
        let start = index * chunk_size_usize;
        let end = ((index + 1) * chunk_size_usize).min(plaintext.len());
        let mut padded = Zeroizing::new(vec![0u8; chunk_size_usize]);
        padded[..end - start].copy_from_slice(&plaintext[start..end]);

        let blob = encrypt_chunk(
            padded,
            &share_file_key,
            &share_file_id,
            ChunkIndex::new(index as u32),
        )
        .map_err(|e| SharingError::Backend(e.to_string()))?;

        let blob_name = Uuid::new_v4().hyphenated().to_string();
        let local_path = temporary_file(staging_directory, "shared-copy")
            .await
            .map_err(|error| SharingError::FileSystem(error.to_string()))?;
        let remote_path = format!("shared/{}/{}.blob", file_share_id, blob_name);

        if let Err(error) = tokio::fs::write(&local_path, &blob).await {
            let _ = tokio::fs::remove_file(&local_path).await;
            discard_uploaded(cloud, uploaded_remote_paths).await;
            return Err(SharingError::CloudOperation(format!(
                "share blob staging write failed (chunk {index}): {error}"
            )));
        }
        if let Err(error) = cloud.upload_blob(&local_path, &remote_path).await {
            let _ = tokio::fs::remove_file(&local_path).await;
            discard_uploaded(cloud, uploaded_remote_paths).await;
            return Err(SharingError::CloudOperation(format!(
                "share blob upload failed (chunk {index}): {error}"
            )));
        }
        let _ = tokio::fs::remove_file(&local_path).await;
        uploaded_remote_paths.push(remote_path);
        chunk_uuids.push(blob_name);
    }

    let wrapped = wrap_file_key(&share_file_key, &share_file_id, key_encryption_key)
        .map_err(|_| SharingError::Backend("share file key wrap failed".to_owned()))?;

    let snapshot = FileShareSnapshot {
        file_share_id: file_share_id.to_owned(),
        share_file_id: share_file_uuid.hyphenated().to_string(),
        share_file_key_wrapped: *wrapped.as_bytes(),
        chunk_uuids,
        chunk_size,
        file_size,
        file_name: node.name.clone(),
        created_at: now_unix_seconds,
    };

    Ok((snapshot, share_file_key))
}

/// Deletes the blobs of a share that couldn't be completed. What fails is left behind.
async fn discard_uploaded(cloud: &dyn CloudTransport, remote_paths: Vec<String>) {
    let mut deletions = Deletions::new(cloud, remote_paths);
    while deletions.next_deleted().await.is_some() {}
}

/// Ensures every physical vault blob backing `chunks` is present in `staging_directory`,
/// downloading any that were cleaned up after a prior cloud sync.
///
/// For epoch-packed chunks `blob_name` already resolves (via `get_chunks`) to the shared epoch
/// blob, so chunks that share a physical blob are de-duplicated and fetched once.
async fn ensure_vault_blobs_local(
    chunks: &[ChunkRecord],
    cloud: &dyn CloudTransport,
    staging_directory: &Path,
) -> Result<(), SharingError> {
    let mut seen: Vec<String> = Vec::new();
    for chunk in chunks {
        if seen.contains(&chunk.blob_name) {
            continue;
        }
        seen.push(chunk.blob_name.clone());

        let flat = staging_directory.join(format!("{}.blob", chunk.blob_name));
        let pending = staging_directory
            .join("pending")
            .join(format!("{}.blob", chunk.blob_name));
        let cache = staging_directory
            .join("cache")
            .join(format!("{}.blob", chunk.blob_name));
        if flat.exists() || pending.exists() || cache.exists() {
            continue;
        }

        let remote = format!("vault/{}.blob", chunk.blob_name);
        cloud
            .download_blob(&remote, &flat, LARGEST_BLOB_BYTES)
            .await
            .map_err(|error| {
                SharingError::CloudOperation(format!(
                    "vault blob fetch failed ({}): {error}",
                    chunk.blob_name
                ))
            })?;
    }
    Ok(())
}

/// Connects to the cloud of a sender with the login from the share package. A lock closes the connection.
///
/// It gets its own rclone, so that a stranger's cloud never meets the user's own login.
pub(crate) fn connect_to_sender(
    connector: &Connector,
    remote: ReceivedRemote,
) -> Result<Arc<RcloneTransport>, CloudTransportError> {
    let binary_path = connector.rclone_binary_path.clone();
    let connection = RcloneTransport::new_for_share(binary_path, remote.login, remote.folder);
    connector.connections.add(connection)
}

/// Fetches the encrypted chunk blobs of a received share into the local
/// staging directory so the caller can decrypt them for preview or export.
///
/// Blobs are stored in `folder_for_blobs` as `<blob_name>.blob`.
/// The function does not decrypt the data: [`crate::sharing::ReceivedFiles`] does that.
///
/// `blob_length` is the size that every chunk must have. The sender's cloud can hold anything, so a larger one
/// is refused before it fills the disk.
///
/// Returns the list of local staging paths (one per chunk). The caller removes them with
/// [`remove_fetched_blobs`].
pub(crate) async fn fetch_received_share_to_local(
    share: &ReceivedShare,
    blob_length: u64,
    cloud: &dyn CloudTransport,
    folder_for_blobs: &Path,
    connector: Option<&Connector>,
) -> Result<Vec<PathBuf>, SharingError> {
    tokio::fs::create_dir_all(folder_for_blobs)
        .await
        .map_err(|error| SharingError::FileSystem(error.to_string()))?;

    let endpoint = &share.cloud_endpoint;
    let text_field = |name: &str| endpoint.get(name).and_then(|value| value.as_str());
    if text_field("provider").is_none() {
        // The sender did not embed credentials. Using the recipient's own transport would
        // target the wrong bucket and silently produce nothing.
        return Err(SharingError::CloudOperation(
            "share download requires sender cloud credentials; \
             only Backblaze B2 and Google Drive shares support cross-user download"
                .into(),
        ));
    }
    let remote = received_remote(DriveScope::ReadOnly, endpoint)?;
    let sender_cloud = match (connector, remote) {
        (Some(connector), Some(remote)) => {
            let connected = connect_to_sender(connector, remote);
            Some(connected.map_err(|error| SharingError::CloudOperation(error.to_string()))?)
        }
        _ => None,
    };
    let (cloud, folder): (&dyn CloudTransport, &str) = match &sender_cloud {
        // Its root is the folder of the share, so the blobs lie directly in it.
        Some(sender_cloud) => (&**sender_cloud, ""),
        None => {
            let folder = text_field("path_prefix").filter(|folder| !folder.is_empty());
            (cloud, folder.ok_or(SharingError::InvalidSharePackage)?)
        }
    };

    let mut local_paths: Vec<PathBuf> = Vec::new();
    for (index, blob_name) in share.blob_names().iter().enumerate() {
        let local_path = folder_for_blobs.join(format!("{blob_name}.blob"));
        local_paths.push(local_path.clone());
        let remote_path = format!("{folder}{blob_name}.blob");
        let fetched = cloud
            .download_blob(&remote_path, &local_path, blob_length)
            .await;
        if let Err(error) = fetched {
            remove_fetched_blobs(&local_paths).await;
            return Err(SharingError::CloudOperation(format!(
                "download failed (chunk {index}): {error}"
            )));
        }
    }

    Ok(local_paths)
}

/// Removes the encrypted chunks that [`fetch_received_share_to_local`] has fetched, as far as possible.
pub(crate) async fn remove_fetched_blobs(paths: &[PathBuf]) {
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::sharing::types::X25519PublicKey;
    use crate::storage::cloud::mock::MockCloudTransport;

    const BLOB_LENGTH: u64 = 4096 + 40;

    fn received_share(cloud_endpoint: serde_json::Value) -> ReceivedShare {
        ReceivedShare {
            share_id: Uuid::new_v4(),
            sender_contact_id: None,
            sender_public_key: X25519PublicKey::new([0u8; 32]),
            file_id: Uuid::new_v4(),
            file_name: "test.txt".to_owned(),
            file_key_wrapped: [0u8; 72],
            chunk_count: 1,
            chunk_size: 4096,
            chunk_uuids: vec![Uuid::new_v4()],
            cloud_endpoint,
            expires_at: None,
            imported_at: 0,
        }
    }

    /// Verifies that a share needs a login and a folder before anything is fetched.
    #[tokio::test]
    async fn test_fetch_refuses_a_share_without_login_or_folder() {
        for (cloud_endpoint, expected) in [
            (json!({ "provider": "mock" }), "invalid share package"),
            (
                json!({ "provider": "mock", "path_prefix": "" }),
                "invalid share package",
            ),
            (
                json!({ "path_prefix": "shared/a/" }),
                "sender cloud credentials",
            ),
            // The share is fine, but its chunk isn't in the cloud.
            (
                json!({ "provider": "mock", "path_prefix": "shared/a/" }),
                "download failed (chunk 0)",
            ),
        ] {
            let staging = tempfile::tempdir().unwrap();
            let share = received_share(cloud_endpoint);
            let cloud = MockCloudTransport::new();

            let result =
                fetch_received_share_to_local(&share, BLOB_LENGTH, &cloud, staging.path(), None)
                    .await;

            let error = result.unwrap_err().to_string();
            assert!(error.contains(expected), "{error} instead of {expected}");
        }
    }

    /// Verifies that chunks which were already fetched don't stay when a later one is refused.
    #[tokio::test]
    async fn test_fetch_removes_the_first_chunk_when_the_second_is_too_large() {
        let staging = tempfile::tempdir().unwrap();
        let cloud = MockCloudTransport::new();
        let mut share = received_share(json!({ "provider": "mock", "path_prefix": "shared/a/" }));
        share.chunk_uuids = vec![Uuid::new_v4(), Uuid::new_v4()];
        let source = staging.path().join("source");
        for (name, length) in share
            .blob_names()
            .iter()
            .zip([BLOB_LENGTH, BLOB_LENGTH + 1])
        {
            std::fs::write(&source, vec![0u8; length as usize]).unwrap();
            let remote_path = format!("shared/a/{name}.blob");
            cloud.upload_blob(&source, &remote_path).await.unwrap();
        }

        let result =
            fetch_received_share_to_local(&share, BLOB_LENGTH, &cloud, staging.path(), None).await;

        let error = result.unwrap_err().to_string();
        assert!(error.contains("chunk 1"), "{error}");
        assert!(error.contains("larger than allowed"), "{error}");
        for name in share.blob_names() {
            assert!(!staging.path().join(format!("{name}.blob")).exists());
        }
    }
}
