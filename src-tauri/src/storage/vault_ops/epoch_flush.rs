//! Epoch buffer flush: packs staged plaintexts into encrypted epoch blobs.

use std::path::Path;

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{
    ChunkIndex, FileId, FileKey, KeyEncryptionKey, compute_checksum, encrypt_chunk,
    generate_file_key, wrap_file_key,
};
use crate::storage::MetadataStore;
use crate::storage::error::StorageError;
use crate::storage::types::{EpochBlobRecord, EpochBufferEntry};

/// Flushes all staged entries in the epoch buffer into one or more encrypted epoch blobs.
///
/// Returns `Ok(())` immediately when the buffer is empty. While a vault is open, use
/// `SessionManager::pack_small_files`, which a lock can stop.
pub async fn flush_epoch_buffer(
    metadata_store: &dyn MetadataStore,
    kek: &KeyEncryptionKey,
    staging_dir: &Path,
    chunk_size_bytes: u64,
) -> Result<(), StorageError> {
    for files in group_small_files(metadata_store, chunk_size_bytes).await? {
        pack_into_blob(files, kek, staging_dir, chunk_size_bytes, metadata_store).await?;
    }
    Ok(())
}

/// Returns the small files that wait in the database, in groups that each fit in one blob.
pub(crate) async fn group_small_files(
    metadata_store: &dyn MetadataStore,
    chunk_size_bytes: u64,
) -> Result<Vec<Vec<EpochBufferEntry>>, StorageError> {
    let mut groups = Vec::new();
    let mut group: Vec<EpochBufferEntry> = Vec::new();
    let mut group_size = 0;
    for entry in metadata_store.get_epoch_buffer_entries().await? {
        if group_size + entry.size_bytes > chunk_size_bytes && !group.is_empty() {
            groups.push(std::mem::take(&mut group));
            group_size = 0;
        }
        group_size += entry.size_bytes;
        group.push(entry);
    }
    if !group.is_empty() {
        groups.push(group);
    }
    Ok(groups)
}

/// Encrypts one group of small files into a blob and commits the result.
///
/// The blob is zero-padded to exactly `chunk_size_bytes` of plaintext. After encryption it is written to
/// `staging_dir`, and the `epoch_blobs` / `chunks` rows are committed atomically. The files in the blob leave
/// the buffer in the same commit, so the others keep their contents if a later blob fails.
///
/// The vault may not be locked and opened again before this is done: that would remove the blob.
pub(crate) async fn pack_into_blob(
    files: Vec<EpochBufferEntry>,
    kek: &KeyEncryptionKey,
    staging_dir: &Path,
    chunk_size_bytes: u64,
    metadata_store: &dyn MetadataStore,
) -> Result<(), StorageError> {
    let mut packed: Zeroizing<Vec<u8>> = Zeroizing::new(Vec::new());
    let mut extents: Vec<(Uuid, u32, u64, u64)> = Vec::new();

    for file in &files {
        let byte_offset = packed.len() as u64;
        let byte_length = file.plaintext.len() as u64;
        packed.extend_from_slice(&file.plaintext);
        extents.push((file.node_id, 0u32, byte_offset, byte_length));
    }

    let chunk_size_usize = usize::try_from(chunk_size_bytes)
        .map_err(|error| StorageError::Database(error.to_string()))?;
    if packed.len() < chunk_size_usize {
        packed.resize(chunk_size_usize, 0u8);
    }

    let epoch_blob_id = Uuid::new_v4();
    let file_key: FileKey = generate_file_key();
    let wrapped_file_key = wrap_file_key(&file_key, &FileId::from_uuid(epoch_blob_id), kek)
        .map_err(StorageError::from)?;

    // Each epoch blob is an independent ciphertext unit with its own key and UUID.
    // Its AEAD FileId is the blob's own UUID, not any constituent file's node UUID — by design.
    let chunk = std::mem::take(&mut packed);
    let encrypted = encrypt_chunk(
        chunk,
        &file_key,
        &FileId::from_uuid(epoch_blob_id),
        ChunkIndex::new(0),
    )
    .map_err(StorageError::from)?;

    let blake3_checksum = compute_checksum(&encrypted).0;
    let size_padded = encrypted.len() as u64;

    let blob_name = epoch_blob_id.hyphenated().to_string();
    let blob_path = staging_dir.join(format!("{blob_name}.blob"));
    tokio::fs::write(&blob_path, &encrypted)
        .await
        .map_err(|error| StorageError::Io(error.to_string()))?;

    let record = EpochBlobRecord {
        epoch_blob_id,
        blob_name,
        file_key_wrapped: wrapped_file_key.as_bytes().to_vec(),
        size_padded,
        blake3_checksum,
    };

    metadata_store.commit_epoch_flush(&record, &extents).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use uuid::Uuid;
    use zeroize::Zeroizing;

    use super::{flush_epoch_buffer, group_small_files, pack_into_blob};
    use crate::crypto::KeyEncryptionKey;
    use crate::storage::mock::MockMetadataStore;
    use crate::storage::sqlcipher::SqlCipherMetadataStore;
    use crate::storage::{MetadataStore, Node, NodeType};

    /// Returns a mock store with epoch enabled.
    fn epoch_store() -> MockMetadataStore {
        MockMetadataStore::new()
    }

    /// Returns a test KEK.
    fn test_kek() -> KeyEncryptionKey {
        KeyEncryptionKey::from_bytes([0xAB; 32])
    }

    /// The disk can be full when the second blob is written. The files that aren't in the first one have
    /// their contents only in the buffer.
    #[tokio::test]
    async fn test_flush_that_stops_after_one_blob_keeps_the_other_files() {
        const CHUNK_SIZE: u64 = 131_072;
        let temp = TempDir::new().unwrap();
        let pending = temp.path().join("pending");
        std::fs::create_dir(&pending).unwrap();
        let database = temp.path().join("vault.db");
        let vault_id = Uuid::new_v4();
        let store = SqlCipherMetadataStore::create(&database, &[4; 32], vault_id, CHUNK_SIZE, true)
            .await
            .unwrap();
        let files = [(); 3].map(|()| Uuid::new_v4());
        for file in files {
            let node = Node::new(
                file,
                None,
                NodeType::File,
                file.to_string(),
                0,
                0,
                60_000,
                Some([1; 72]),
            );
            store.insert_node(&node).await.unwrap();
            store
                .stage_epoch_entry(file, Zeroizing::new(vec![5; 60_000]))
                .await
                .unwrap();
        }

        let key = test_kek();
        let mut groups = group_small_files(&store, CHUNK_SIZE).await.unwrap();
        assert_eq!(groups.len(), 2);
        let second = groups.pop().unwrap();
        let first = groups.pop().unwrap();
        pack_into_blob(first, &key, &pending, CHUNK_SIZE, &store)
            .await
            .unwrap();
        std::fs::remove_dir_all(&pending).unwrap();
        pack_into_blob(second, &key, &pending, CHUNK_SIZE, &store)
            .await
            .expect_err("the second blob can't be written");

        assert_eq!(store.get_epoch_buffer_node_ids().await.unwrap().len(), 1);
        std::fs::create_dir(&pending).unwrap();
        flush_epoch_buffer(&store, &key, &pending, CHUNK_SIZE)
            .await
            .unwrap();
        for file in files {
            assert_eq!(store.get_chunks(file).await.unwrap().len(), 1);
        }
    }

    /// Flush on empty buffer is a no-op.
    #[tokio::test]
    async fn test_flush_empty_buffer_is_noop() {
        let temp = TempDir::new().expect("temp dir should be created");
        let store = epoch_store();
        let kek = test_kek();

        let result = flush_epoch_buffer(&store, &kek, temp.path(), 4_194_304).await;

        assert!(result.is_ok());
        let entries = store.get_epoch_buffer_entries().await.expect("should list");
        assert!(entries.is_empty());
    }

    /// One small file fills one epoch blob and clears the buffer.
    #[tokio::test]
    async fn test_flush_one_small_file_produces_one_epoch_blob() {
        let temp = TempDir::new().expect("temp dir should be created");
        let store = epoch_store();
        let kek = test_kek();
        let node_id = Uuid::new_v4();

        let plaintext = vec![0xBEu8; 512];
        store
            .stage_epoch_entry(node_id, Zeroizing::new(plaintext.clone()))
            .await
            .expect("stage should succeed");

        flush_epoch_buffer(&store, &kek, temp.path(), 4_194_304)
            .await
            .expect("flush should succeed");

        let buffer = store.get_epoch_buffer_entries().await.expect("should list");
        assert!(buffer.is_empty(), "buffer should be cleared after flush");

        let chunks = store
            .get_chunks(node_id)
            .await
            .expect("chunks should be readable");
        assert_eq!(chunks.len(), 1, "one chunk row should be created");
        assert!(
            chunks[0].epoch_blob_id.is_some(),
            "chunk should reference an epoch blob"
        );
        assert_eq!(
            chunks[0].byte_offset,
            Some(0),
            "byte_offset should be 0 for first entry"
        );
        assert_eq!(
            chunks[0].byte_length,
            Some(plaintext.len() as u64),
            "byte_length should match plaintext size"
        );
    }

    /// Entries totalling exactly chunk_size_bytes produce exactly one blob.
    #[tokio::test]
    async fn test_flush_exactly_full_blob() {
        let temp = TempDir::new().expect("temp dir should be created");
        let store = epoch_store();
        let kek = test_kek();
        let chunk_size: u64 = 1024;

        let node_id = Uuid::new_v4();
        store
            .stage_epoch_entry(node_id, Zeroizing::new(vec![0x11u8; 1024]))
            .await
            .expect("stage should succeed");

        flush_epoch_buffer(&store, &kek, temp.path(), chunk_size)
            .await
            .expect("flush should succeed");

        let chunks = store
            .get_chunks(node_id)
            .await
            .expect("chunks should be readable");
        assert_eq!(chunks.len(), 1, "exactly one blob expected");
    }

    /// Entries totalling more than chunk_size_bytes produce two blobs.
    #[tokio::test]
    async fn test_flush_overflow_produces_two_blobs() {
        let temp = TempDir::new().expect("temp dir should be created");
        let store = epoch_store();
        let kek = test_kek();
        let chunk_size: u64 = 512;

        let node_a = Uuid::new_v4();
        let node_b = Uuid::new_v4();
        store
            .stage_epoch_entry(node_a, Zeroizing::new(vec![0x11u8; 400]))
            .await
            .expect("stage a should succeed");
        store
            .stage_epoch_entry(node_b, Zeroizing::new(vec![0x22u8; 200]))
            .await
            .expect("stage b should succeed");

        flush_epoch_buffer(&store, &kek, temp.path(), chunk_size)
            .await
            .expect("flush should succeed");

        let chunks_a = store
            .get_chunks(node_a)
            .await
            .expect("chunks a should be readable");
        let chunks_b = store
            .get_chunks(node_b)
            .await
            .expect("chunks b should be readable");
        assert_eq!(chunks_a.len(), 1);
        assert_eq!(chunks_b.len(), 1);
        assert_ne!(
            chunks_a[0].epoch_blob_id, chunks_b[0].epoch_blob_id,
            "overflow should produce two distinct epoch blobs"
        );
    }
}
