//! Decrypts a file from its encrypted chunks on this computer, also a file from somebody else. Only small files
//! that are packed together have another way, in `decrypt_file.rs`.

use std::path::{Path, PathBuf};

use tokio::fs::File;
use tokio::io::{AsyncReadExt, BufReader};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{
    Blake3Hash, ChunkIndex, FileId, FileKey, decrypt_chunk, decrypt_chunk_without_checksum,
    verify_checksum,
};
use crate::storage::error::StorageError;
use crate::storage::pipeline::destination_file::DestinationFile;
use crate::storage::validation::{
    MAX_CHUNK_SIZE_BYTES, validate_blob_name_uuid_v4, validate_chunk_size_bytes,
};

/// What encryption adds to a chunk: the nonce (24 bytes) and the tag (16 bytes).
const ENCRYPTION_OVERHEAD_BYTES: u64 = 40;
/// No encrypted chunk of any vault is larger.
pub(crate) const LARGEST_BLOB_BYTES: u64 = MAX_CHUNK_SIZE_BYTES + ENCRYPTION_OVERHEAD_BYTES;

/// Is called with the number of bytes that are done, and the size of the file.
pub(crate) type Progress<'a> = Option<&'a (dyn Fn(u64, u64) + Send + Sync)>;

/// One encrypted chunk of a file.
pub(crate) struct EncryptedChunk<'a> {
    /// Name of the file with the chunk, without `.blob`.
    pub(crate) blob_name: &'a str,
    /// The checksum from the vault's database. `None` for a file from somebody else: a share package has
    /// no checksums, so only the encryption shows that nothing was changed.
    pub(crate) checksum: Option<Blake3Hash>,
}

/// A file in encrypted chunks, with everything that is needed to decrypt it.
pub(crate) struct EncryptedFile<'a> {
    file_id: FileId,
    file_key: &'a FileKey,
    file_size: u64,
    chunk_size_bytes: u64,
    chunks: Vec<EncryptedChunk<'a>>,
    blob_directory: &'a Path,
}

impl<'a> EncryptedFile<'a> {
    /// Describes a file. `chunks` must be in the order of the file.
    ///
    /// # Errors
    /// If the chunk size isn't allowed, or the sizes don't fit together. They can come from somebody else, and
    /// decide how much memory is used.
    pub(crate) fn new(
        file_id: Uuid,
        file_key: &'a FileKey,
        file_size: u64,
        chunk_size_bytes: u64,
        chunks: Vec<EncryptedChunk<'a>>,
        blob_directory: &'a Path,
    ) -> Result<Self, StorageError> {
        validate_chunk_size_bytes(chunk_size_bytes)?;
        if chunks.len() as u64 != file_size.div_ceil(chunk_size_bytes) {
            return Err(StorageError::ConstraintViolation(
                "chunk list is malformed: the number of chunks doesn't fit the size of the file"
                    .to_owned(),
            ));
        }
        Ok(Self {
            file_id: FileId::from_uuid(file_id),
            file_key,
            file_size,
            chunk_size_bytes,
            chunks,
            blob_directory,
        })
    }

    /// Returns how many bytes every encrypted chunk has, also the last one.
    pub(crate) fn blob_length(&self) -> u64 {
        self.chunk_size_bytes + ENCRYPTION_OVERHEAD_BYTES
    }

    /// Returns the contents of the file, which are only in memory. The caller limits the size.
    pub(crate) async fn decrypt_to_memory(
        &self,
        progress: Progress<'_>,
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        // With enough room from the start, the contents are never moved, which would leave a copy behind.
        let mut contents = Zeroizing::new(Vec::with_capacity(to_usize(self.file_size)?));
        for index in 0..self.chunks.len() {
            contents.extend_from_slice(&self.decrypt_chunk_at(index).await?);
            if let Some(report) = progress {
                report(contents.len() as u64, self.file_size);
            }
        }
        Ok(contents)
    }

    /// Saves the file to the place that the user chose. See [`DestinationFile`] for what happens to other
    /// files there.
    pub(crate) async fn decrypt_to_file(
        &self,
        destination: &Path,
        progress: Progress<'_>,
    ) -> Result<(), StorageError> {
        let mut file = DestinationFile::create(destination).await?;
        let mut bytes_written = 0;
        for index in 0..self.chunks.len() {
            let contents = self.decrypt_chunk_at(index).await?;
            file.write(&contents).await?;
            bytes_written += contents.len() as u64;
            if let Some(report) = progress {
                report(bytes_written, self.file_size);
            }
        }
        file.finish().await
    }

    /// Returns the contents of one chunk, without the padding after the end of the file.
    pub(super) async fn decrypt_chunk_at(
        &self,
        index: usize,
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        let chunk = self.chunks.get(index).ok_or_else(|| {
            StorageError::ConstraintViolation("the file has no such chunk".to_owned())
        })?;
        validate_blob_name_uuid_v4(chunk.blob_name)?;
        let blob_path = resolve_blob_path(self.blob_directory, chunk.blob_name).await;
        let blob = read_encrypted_blob(&blob_path, self.blob_length()).await?;

        let chunk_index =
            ChunkIndex::new(u32::try_from(index).map_err(|_| {
                StorageError::ConstraintViolation("chunk index overflow".to_owned())
            })?);
        let mut contents = match &chunk.checksum {
            Some(checksum) => {
                let verified_blob = verify_checksum(blob, checksum)?;
                decrypt_chunk(verified_blob, self.file_key, &self.file_id, chunk_index)?
            }
            None => {
                decrypt_chunk_without_checksum(&blob, self.file_key, &self.file_id, chunk_index)?
            }
        };
        let bytes_before = index as u64 * self.chunk_size_bytes;
        let bytes_left = self.file_size.saturating_sub(bytes_before);
        contents.truncate(to_usize(bytes_left.min(self.chunk_size_bytes))?);
        Ok(contents)
    }
}

fn to_usize(size: u64) -> Result<usize, StorageError> {
    usize::try_from(size)
        .map_err(|_| StorageError::ConstraintViolation("size overflows usize".to_owned()))
}

/// Resolves the path of a blob from its name by checking, in order, the
/// `pending/` subdirectory, the `cache/` subdirectory, then falling back to
/// flat staging for backwards-compatibility with blobs written before migration.
pub(super) async fn resolve_blob_path(staging_dir: &Path, blob_name: &str) -> PathBuf {
    let pending = staging_dir
        .join("pending")
        .join(format!("{blob_name}.blob"));
    if tokio::fs::try_exists(&pending).await.unwrap_or(false) {
        return pending;
    }
    let cache = staging_dir.join("cache").join(format!("{blob_name}.blob"));
    if tokio::fs::try_exists(&cache).await.unwrap_or(false) {
        return cache;
    }
    staging_dir.join(format!("{blob_name}.blob"))
}

/// Reads one encrypted blob with strict fixed-size bounds.
async fn read_encrypted_blob(
    blob_path: &Path,
    expected_blob_len: u64,
) -> Result<Vec<u8>, StorageError> {
    let blob_metadata = tokio::fs::metadata(blob_path)
        .await
        .map_err(|error| StorageError::Io(error.to_string()))?;
    if blob_metadata.len() != expected_blob_len {
        return Err(StorageError::ConstraintViolation(
            "encrypted blob length mismatch for configured chunk_size_bytes".to_owned(),
        ));
    }
    let expected_blob_len_usize = usize::try_from(expected_blob_len)
        .map_err(|error| StorageError::Database(error.to_string()))?;
    let encrypted_blob_file = File::open(blob_path)
        .await
        .map_err(|error| StorageError::Io(error.to_string()))?;
    let mut encrypted_blob_reader = BufReader::new(encrypted_blob_file);
    let mut encrypted_blob = vec![0u8; expected_blob_len_usize];
    encrypted_blob_reader
        .read_exact(&mut encrypted_blob)
        .await
        .map_err(|error| StorageError::Io(error.to_string()))?;
    Ok(encrypted_blob)
}
