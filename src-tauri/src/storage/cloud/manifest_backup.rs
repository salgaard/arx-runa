//! Manifest cloud-backup primitives and orchestration.
//!
//! This module owns the canonical manifest-backup cloud path, AEAD wire-format
//! primitives, and upload/download orchestration for SQLCipher manifest backup
//! snapshots.

use std::io::{ErrorKind, Write};
use std::path::Path;

use chacha20poly1305::{
    AeadInPlace, KeyInit, XChaCha20Poly1305, aead::generic_array::GenericArray,
};
use thiserror::Error;
use zeroize::Zeroizing;

use super::confirmed_upload::upload_and_read_back;
use super::{CloudTransport, CloudTransportError};
use crate::crypto::SqlcipherKey;
use crate::crypto::VaultId;
use crate::crypto::error::CryptoError;
use crate::crypto::nonce::generate_nonce;
use crate::storage::error::StorageError;
use crate::storage::schema::{validate_manifest_meta, validate_schema_integrity};
use crate::storage::sqlcipher::open_sqlcipher;
use crate::storage::staging::{ensure_staging_directory, write_owner_only};

const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// Canonical cloud blob path for the encrypted manifest backup.
pub const MANIFEST_BACKUP_BLOB_NAME: &str = "manifest/manifest-backup.blob";
/// Upload-side local staging filename for the encrypted backup wire payload.
pub(crate) const MANIFEST_BACKUP_UPLOAD_STAGING_FILE_NAME: &str = "manifest-backup-staging.blob";
/// Download-side local staging filename for the encrypted backup wire payload.
pub(crate) const MANIFEST_BACKUP_DOWNLOAD_STAGING_FILE_NAME: &str = "manifest-backup-download.blob";
/// Local export filename used by `sqlcipher_export` before AEAD encryption.
pub(crate) const MANIFEST_EXPORT_FILE_NAME: &str = "manifest-export.db";

/// Errors produced while syncing `manifest/manifest-backup.blob`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ManifestBackupSyncError {
    /// Staging-directory or staging-file I/O failed.
    #[error("manifest-backup staging I/O failed: {0}")]
    StagingIo(String),
    /// SQLCipher plaintext export failed.
    #[error("manifest export failed: {0}")]
    Vacuum(String),
    /// Reading the exported SQLCipher snapshot failed.
    #[error("manifest export read failed: {0}")]
    ExportRead(String),
    /// AEAD encryption/decryption failed.
    #[error("manifest-backup cryptographic operation failed")]
    CryptoFailed,
    /// Cloud transport operation failed.
    #[error("manifest-backup cloud transport failed: {0}")]
    Transport(#[from] CloudTransportError),
    /// SQLCipher integrity verification failed after decrypt/persist.
    #[error("manifest-backup integrity check failed")]
    IntegrityCheckFailed,
    /// Persisting decrypted SQLCipher bytes to the destination path failed.
    #[error("manifest destination DB persist I/O failed: {0}")]
    DbPersistIo(String),
}

/// Encrypts caller-owned `plaintext` under `manifest_key` with XChaCha20-Poly1305.
///
/// AAD is `vault_id.as_bytes()` (16 bytes), binding the ciphertext to vault identity.
/// The manifest is a single non-chunked blob; `chunk_index` has no meaning here and
/// the `file_id || chunk_index` format used for chunk AEAD does not apply.
/// Returns the wire-format blob `[nonce || ciphertext || tag]`.
pub(crate) fn encrypt_manifest_backup(
    mut plaintext: Zeroizing<Vec<u8>>,
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
) -> Result<Vec<u8>, CryptoError> {
    let nonce_bytes = generate_nonce();
    let cipher = XChaCha20Poly1305::new(GenericArray::from_slice(manifest_key));
    let nonce = GenericArray::from_slice(&nonce_bytes);
    let tag = cipher
        .encrypt_in_place_detached(nonce, vault_id.as_bytes(), plaintext.as_mut_slice())
        .map_err(|_| CryptoError::EncryptionFailed)?;

    let mut wire = Vec::with_capacity(NONCE_LEN + plaintext.len() + TAG_LEN);
    wire.extend_from_slice(&nonce_bytes);
    wire.extend_from_slice(&plaintext);
    wire.extend_from_slice(tag.as_slice());
    Ok(wire)
}

/// Decrypts a wire-format manifest backup blob under `manifest_key`.
///
/// AAD is `vault_id.as_bytes()` (16 bytes); decryption fails if vault identity does not match.
/// Returns plaintext bytes wrapped in [`Zeroizing`] for controlled lifetime.
pub(crate) fn decrypt_manifest_backup(
    wire: &[u8],
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if wire.len() < NONCE_LEN + TAG_LEN {
        return Err(CryptoError::DecryptionFailed);
    }
    let nonce_slice = &wire[..NONCE_LEN];
    let ciphertext_slice = &wire[NONCE_LEN..wire.len() - TAG_LEN];
    let tag_slice = &wire[wire.len() - TAG_LEN..];

    let cipher = XChaCha20Poly1305::new(GenericArray::from_slice(manifest_key));
    let nonce = GenericArray::from_slice(nonce_slice);
    let tag = GenericArray::from_slice(tag_slice);

    let mut plaintext: Zeroizing<Vec<u8>> = Zeroizing::new(ciphertext_slice.to_vec());
    cipher
        .decrypt_in_place_detached(nonce, vault_id.as_bytes(), plaintext.as_mut_slice(), tag)
        .map_err(|_| CryptoError::DecryptionFailed)?;
    Ok(plaintext)
}

/// Exports, encrypts, and uploads a manifest backup to the canonical cloud path. Returns the checksum
/// of what was uploaded, once the storage shows it.
pub async fn upload_manifest_backup(
    vault_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
) -> Result<String, ManifestBackupSyncError> {
    upload_manifest_to(
        MANIFEST_BACKUP_BLOB_NAME,
        vault_db_path,
        sqlcipher_key,
        manifest_key,
        vault_id,
        cloud_transport,
        staging_dir,
    )
    .await
}

/// Like [`upload_manifest_backup`], to another path in the cloud.
pub(super) async fn upload_manifest_to(
    remote_path: &str,
    vault_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
) -> Result<String, ManifestBackupSyncError> {
    ensure_staging_directory(staging_dir)
        .await
        .map_err(|error| ManifestBackupSyncError::StagingIo(error.to_string()))?;

    let export_path = staging_dir.join(MANIFEST_EXPORT_FILE_NAME);
    remove_file_if_present(&export_path)
        .await
        .map_err(|error| ManifestBackupSyncError::StagingIo(error.to_string()))?;

    let vault_db_path = vault_db_path.to_path_buf();
    let export_path_for_task = export_path.clone();
    let sqlcipher_key = sqlcipher_key.with_exposed(SqlcipherKey::from_slice);
    tokio::task::spawn_blocking(move || {
        run_vacuum_into_export(&vault_db_path, &sqlcipher_key, &export_path_for_task)
    })
    .await
    .map_err(|error| ManifestBackupSyncError::Vacuum(error.to_string()))??;

    let plaintext = match tokio::fs::read(&export_path).await {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(error) => {
            let _ = remove_file_if_present(&export_path).await;
            return Err(ManifestBackupSyncError::ExportRead(error.to_string()));
        }
    };
    remove_file_if_present(&export_path)
        .await
        .map_err(|error| ManifestBackupSyncError::StagingIo(error.to_string()))?;

    let wire = encrypt_manifest_backup(plaintext, manifest_key, vault_id)
        .map_err(|_| ManifestBackupSyncError::CryptoFailed)?;

    let upload_staging_path = staging_dir.join(MANIFEST_BACKUP_UPLOAD_STAGING_FILE_NAME);
    write_owner_only(&upload_staging_path, &wire)
        .await
        .map_err(|error| ManifestBackupSyncError::StagingIo(error.to_string()))?;

    if let Err(error) =
        upload_and_read_back(cloud_transport, &upload_staging_path, remote_path).await
    {
        let _ = remove_file_if_present(&upload_staging_path).await;
        return Err(ManifestBackupSyncError::Transport(error));
    }

    if let Err(cleanup_error) = remove_file_if_present(&upload_staging_path).await {
        tracing::warn!(
            ?cleanup_error,
            "manifest-backup upload staging cleanup failed after successful upload"
        );
    }

    Ok(checksum_of(&wire))
}

/// Tells one manifest backup from another without decrypting it.
pub(super) fn checksum_of(wire: &[u8]) -> String {
    blake3::hash(wire).to_hex().to_string()
}

/// Returns the checksum of the manifest backup in the cloud, also if it can't be decrypted.
pub(crate) async fn read_manifest_checksum(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
) -> Result<String, ManifestBackupSyncError> {
    let wire = download_encrypted_manifest(MANIFEST_BACKUP_BLOB_NAME, cloud_transport, staging_dir)
        .await?;
    Ok(checksum_of(&wire))
}

/// Downloads the encrypted manifest backup at `remote_path` into memory.
pub(super) async fn download_encrypted_manifest(
    remote_path: &str,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
) -> Result<Vec<u8>, ManifestBackupSyncError> {
    ensure_staging_directory(staging_dir)
        .await
        .map_err(|error| ManifestBackupSyncError::StagingIo(error.to_string()))?;

    let download_staging_path = staging_dir.join(MANIFEST_BACKUP_DOWNLOAD_STAGING_FILE_NAME);
    remove_file_if_present(&download_staging_path)
        .await
        .map_err(|error| ManifestBackupSyncError::StagingIo(error.to_string()))?;

    if let Err(error) = cloud_transport
        .download_blob(remote_path, &download_staging_path)
        .await
    {
        let _ = remove_file_if_present(&download_staging_path).await;
        return Err(ManifestBackupSyncError::Transport(error));
    }

    // Some rclone backends exit 0 without creating the local file when the
    // remote blob does not yet exist. Detect this and surface it as NotFound
    // so the caller handles an absent backup the same as a transport NotFound.
    match tokio::fs::try_exists(&download_staging_path).await {
        Ok(true) => {}
        Ok(false) => {
            return Err(ManifestBackupSyncError::Transport(
                CloudTransportError::NotFound,
            ));
        }
        Err(error) => {
            return Err(ManifestBackupSyncError::StagingIo(error.to_string()));
        }
    }

    match tokio::fs::read(&download_staging_path).await {
        Ok(bytes) => {
            if let Err(cleanup_error) = remove_file_if_present(&download_staging_path).await {
                tracing::warn!(
                    ?cleanup_error,
                    "manifest-backup download staging cleanup failed after read"
                );
            }
            Ok(bytes)
        }
        Err(error) => {
            let _ = remove_file_if_present(&download_staging_path).await;
            Err(ManifestBackupSyncError::StagingIo(error.to_string()))
        }
    }
}

/// Downloads, decrypts, persists, and integrity-checks a manifest backup. Returns its checksum.
///
/// Changes nothing in the downloaded database. If it becomes the database of the vault, call
/// [`super::folder_check::note_fetched_copy`] once it is open.
pub async fn download_manifest_backup(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
    destination_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
) -> Result<String, ManifestBackupSyncError> {
    refuse_existing_database(destination_db_path).await?;
    let wire = download_encrypted_manifest(MANIFEST_BACKUP_BLOB_NAME, cloud_transport, staging_dir)
        .await?;
    open_encrypted_manifest(
        &wire,
        manifest_key,
        vault_id,
        destination_db_path,
        sqlcipher_key,
    )
    .await?;
    Ok(checksum_of(&wire))
}

/// Fails if there is already a file where a manifest backup will be saved. Call it before the download.
pub(super) async fn refuse_existing_database(
    destination_db_path: &Path,
) -> Result<(), ManifestBackupSyncError> {
    if tokio::fs::try_exists(destination_db_path)
        .await
        .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.to_string()))?
    {
        return Err(ManifestBackupSyncError::DbPersistIo(
            "destination exists".to_owned(),
        ));
    }
    Ok(())
}

/// Decrypts, persists, and integrity-checks a manifest backup that has been downloaded.
///
/// Call [`refuse_existing_database`] first: this replaces a file at the destination.
pub(super) async fn open_encrypted_manifest(
    wire: &[u8],
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
    destination_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
) -> Result<(), ManifestBackupSyncError> {
    let plaintext = decrypt_manifest_backup(wire, manifest_key, vault_id)
        .map_err(|_| ManifestBackupSyncError::CryptoFailed)?;

    if let Some(parent) = destination_db_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.to_string()))?;
    } else {
        return Err(ManifestBackupSyncError::DbPersistIo(
            "destination path has no parent".to_owned(),
        ));
    }

    let destination_db_path = destination_db_path.to_path_buf();
    let destination_for_persist = destination_db_path.clone();
    tokio::task::spawn_blocking(move || {
        persist_manifest_database_atomically(&destination_for_persist, plaintext)
    })
    .await
    .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.to_string()))??;

    let destination_for_integrity = destination_db_path.clone();
    let verify_key = sqlcipher_key.with_exposed(SqlcipherKey::from_slice);
    let integrity_join = tokio::task::spawn_blocking(move || {
        verify_manifest_database_integrity(&destination_for_integrity, &verify_key)
    })
    .await;
    let integrity_result = match integrity_join {
        Ok(result) => result,
        Err(_) => {
            let _ = remove_file_if_present(&destination_db_path).await;
            return Err(ManifestBackupSyncError::IntegrityCheckFailed);
        }
    };
    if let Err(error) = integrity_result {
        let _ = remove_file_if_present(&destination_db_path).await;
        return Err(error);
    }

    Ok(())
}

/// Exports the vault manifest as a SQLCipher snapshot using `VACUUM INTO`.
///
/// The output is a SQLCipher-encrypted database in passphrase mode using the
/// same key as the source.  The caller AEAD-encrypts the resulting bytes
/// before upload so that the cloud receives only opaque ciphertext.
fn run_vacuum_into_export(
    vault_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
    export_path: &Path,
) -> Result<(), ManifestBackupSyncError> {
    let conn = open_sqlcipher(vault_db_path, sqlcipher_key)
        .map_err(|error| ManifestBackupSyncError::Vacuum(error.to_string()))?;
    let export_path_str = export_path
        .to_str()
        .ok_or_else(|| {
            ManifestBackupSyncError::Vacuum("export path is not valid UTF-8".to_owned())
        })?
        .replace('\'', "''");
    conn.execute_batch(&format!("VACUUM INTO '{export_path_str}'"))
        .map_err(|error| ManifestBackupSyncError::Vacuum(error.to_string()))?;
    drop(conn);

    crate::platform::permissions::set_file_private_permissions(export_path)
        .map_err(|error| ManifestBackupSyncError::StagingIo(error.to_string()))?;

    Ok(())
}

/// Persists decrypted SQLCipher bytes atomically to the destination path.
fn persist_manifest_database_atomically(
    destination_db_path: &Path,
    plaintext: Zeroizing<Vec<u8>>,
) -> Result<(), ManifestBackupSyncError> {
    let parent = destination_db_path.parent().ok_or_else(|| {
        ManifestBackupSyncError::DbPersistIo("destination path has no parent".to_owned())
    })?;
    let mut temporary_file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.to_string()))?;
    temporary_file
        .write_all(plaintext.as_slice())
        .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.to_string()))?;
    temporary_file
        .as_file()
        .sync_all()
        .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.to_string()))?;
    crate::platform::permissions::set_file_private_permissions(temporary_file.path())
        .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.to_string()))?;
    temporary_file
        .persist_noclobber(destination_db_path)
        .map_err(|error| ManifestBackupSyncError::DbPersistIo(error.error.to_string()))?;
    Ok(())
}

/// Verifies that the persisted manifest database satisfies canonical schema invariants.
///
/// The database is a SQLCipher file produced by `VACUUM INTO` (passphrase mode),
/// so it must be opened with the same key used during upload.
fn verify_manifest_database_integrity(
    destination_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
) -> Result<(), ManifestBackupSyncError> {
    let check = || {
        let conn = open_sqlcipher(destination_db_path, sqlcipher_key)?;
        validate_schema_integrity(&conn)?;
        validate_manifest_meta(&conn)
    };
    check().map_err(|error| match error {
        // For example a virus scanner that looks at the new file. The list itself can be fine.
        StorageError::Io(error) => ManifestBackupSyncError::DbPersistIo(error),
        _ => ManifestBackupSyncError::IntegrityCheckFailed,
    })
}

/// Removes a file if present, tolerating missing-file races.
async fn remove_file_if_present(path: &Path) -> Result<(), std::io::Error> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tempfile::tempdir;
    use uuid::Uuid;

    use super::*;
    use crate::storage::SqlCipherMetadataStore;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
    use crate::storage::sqlcipher::open_sqlcipher;

    /// Creates a `SqlcipherKey` from fixed test bytes.
    fn sqlcipher_key_from_bytes(bytes: [u8; 32]) -> SqlcipherKey {
        SqlcipherKey::from_slice(&bytes)
    }

    /// Seeds a SQLCipher manifest database on disk for upload tests.
    async fn create_manifest_database(path: &Path, sqlcipher_key: &[u8; 32]) {
        let _store =
            SqlCipherMetadataStore::create(path, sqlcipher_key, Uuid::new_v4(), 4_194_304, false)
                .await
                .expect("manifest database must be created");
    }

    /// Uploads caller-provided bytes to a remote path using `MockCloudTransport`.
    async fn upload_raw_remote_blob(
        cloud_transport: &MockCloudTransport,
        temp_root: &Path,
        remote_path: &str,
        bytes: &[u8],
    ) {
        let source_path = temp_root.join("raw-remote-seed.blob");
        tokio::fs::write(&source_path, bytes)
            .await
            .expect("raw seed write must succeed");
        cloud_transport
            .upload_blob(&source_path, remote_path)
            .await
            .expect("raw seed upload must succeed");
    }

    #[tokio::test]
    async fn test_manifest_backup_round_trip_returns_plaintext() {
        let manifest_key = [0x11u8; 32];
        let vault_id = VaultId::new([0x01u8; 16]);
        let plaintext = b"CREATE TABLE foo (id INTEGER);";

        let wire =
            encrypt_manifest_backup(Zeroizing::new(plaintext.to_vec()), &manifest_key, &vault_id)
                .expect("encrypt must succeed");
        let recovered =
            decrypt_manifest_backup(&wire, &manifest_key, &vault_id).expect("decrypt must succeed");

        assert_eq!(recovered.as_slice(), plaintext);
    }

    #[tokio::test]
    async fn test_manifest_backup_wrong_key_returns_decryption_failed() {
        let vault_id = VaultId::new([0x01u8; 16]);
        let wire = encrypt_manifest_backup(
            Zeroizing::new(b"payload".to_vec()),
            &[0x11u8; 32],
            &vault_id,
        )
        .expect("encrypt must succeed");

        let result = decrypt_manifest_backup(&wire, &[0x22u8; 32], &vault_id);

        assert!(matches!(result, Err(CryptoError::DecryptionFailed)));
    }

    #[tokio::test]
    async fn test_manifest_backup_truncated_wire_returns_decryption_failed() {
        let vault_id = VaultId::new([0x01u8; 16]);
        let result = decrypt_manifest_backup(&[0u8; 10], &[0x11u8; 32], &vault_id);

        assert!(matches!(result, Err(CryptoError::DecryptionFailed)));
    }

    #[tokio::test]
    async fn test_manifest_backup_corrupted_tag_returns_decryption_failed() {
        let manifest_key = [0x11u8; 32];
        let vault_id = VaultId::new([0x01u8; 16]);
        let mut wire = encrypt_manifest_backup(
            Zeroizing::new(b"payload".to_vec()),
            &manifest_key,
            &vault_id,
        )
        .expect("encrypt must succeed");
        let tag_index = wire.len() - 1;
        wire[tag_index] ^= 0x01;

        let result = decrypt_manifest_backup(&wire, &manifest_key, &vault_id);

        assert!(matches!(result, Err(CryptoError::DecryptionFailed)));
    }

    #[tokio::test]
    async fn test_manifest_backup_wrong_vault_id_returns_decryption_failed() {
        let manifest_key = [0x11u8; 32];
        let vault_id_a = VaultId::new([0xAAu8; 16]);
        let vault_id_b = VaultId::new([0xBBu8; 16]);
        let wire = encrypt_manifest_backup(
            Zeroizing::new(b"payload".to_vec()),
            &manifest_key,
            &vault_id_a,
        )
        .expect("encrypt must succeed");

        let result = decrypt_manifest_backup(&wire, &manifest_key, &vault_id_b);

        assert!(
            matches!(result, Err(CryptoError::DecryptionFailed)),
            "cross-vault substitution must be rejected"
        );
    }

    #[tokio::test]
    async fn test_upload_manifest_backup_writes_canonical_remote_path_and_cleans_staging() {
        let temp = tempdir().expect("tempdir must succeed");
        let source_db_path = temp.path().join("source.db");
        let staging_dir = temp.path().join("staging");
        let sqlcipher_key_bytes = [0x41u8; 32];
        let sqlcipher_key = sqlcipher_key_from_bytes(sqlcipher_key_bytes);
        let manifest_key = [0x51u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        create_manifest_database(&source_db_path, &sqlcipher_key_bytes).await;
        upload_manifest_backup(
            &source_db_path,
            &sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &staging_dir,
        )
        .await
        .expect("upload must succeed");

        let downloaded_path = temp.path().join("downloaded-wire.blob");
        cloud_transport
            .download_blob(MANIFEST_BACKUP_BLOB_NAME, &downloaded_path)
            .await
            .expect("canonical remote blob must exist");
        let downloaded_wire = tokio::fs::read(&downloaded_path)
            .await
            .expect("downloaded wire must be readable");
        assert!(downloaded_wire.len() > NONCE_LEN + TAG_LEN);
        assert!(!staging_dir.join(MANIFEST_EXPORT_FILE_NAME).exists());
        assert!(
            !staging_dir
                .join(MANIFEST_BACKUP_UPLOAD_STAGING_FILE_NAME)
                .exists()
        );
    }

    #[tokio::test]
    async fn test_upload_manifest_backup_transport_failure_removes_staging_file() {
        let temp = tempdir().expect("tempdir must succeed");
        let source_db_path = temp.path().join("source.db");
        let staging_dir = temp.path().join("staging");
        let sqlcipher_key_bytes = [0x42u8; 32];
        let sqlcipher_key = sqlcipher_key_from_bytes(sqlcipher_key_bytes);
        let manifest_key = [0x52u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        create_manifest_database(&source_db_path, &sqlcipher_key_bytes).await;
        cloud_transport
            .inject_failure(MANIFEST_BACKUP_BLOB_NAME, CloudTransportErrorKind::Timeout)
            .await;

        let result = upload_manifest_backup(
            &source_db_path,
            &sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &staging_dir,
        )
        .await;

        assert!(matches!(
            result,
            Err(ManifestBackupSyncError::Transport(
                CloudTransportError::Timeout
            ))
        ));
        assert!(
            !staging_dir
                .join(MANIFEST_BACKUP_UPLOAD_STAGING_FILE_NAME)
                .exists()
        );
    }

    #[tokio::test]
    async fn test_upload_manifest_backup_encrypt_upload_download_decrypt_round_trip() {
        let temp = tempdir().expect("tempdir must succeed");
        let source_db_path = temp.path().join("source.db");
        let recovered_db_path = temp.path().join("recovered.db");
        let upload_staging_dir = temp.path().join("upload-staging");
        let download_staging_dir = temp.path().join("download-staging");
        let sqlcipher_key_bytes = [0x43u8; 32];
        let sqlcipher_key = sqlcipher_key_from_bytes(sqlcipher_key_bytes);
        let manifest_key = [0x53u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        create_manifest_database(&source_db_path, &sqlcipher_key_bytes).await;
        upload_manifest_backup(
            &source_db_path,
            &sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &upload_staging_dir,
        )
        .await
        .expect("upload must succeed");

        download_manifest_backup(
            &cloud_transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &recovered_db_path,
            &sqlcipher_key,
        )
        .await
        .expect("download must succeed");

        let connection = open_sqlcipher(&recovered_db_path, &sqlcipher_key)
            .expect("recovered database must open");
        let table_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'manifest_meta'",
                [],
                |row| row.get(0),
            )
            .expect("metadata table query must succeed");
        assert_eq!(table_count, 1);
    }

    #[tokio::test]
    async fn test_download_manifest_backup_missing_manifest_meta_returns_integrity_check_failed() {
        let temp = tempdir().expect("tempdir must succeed");
        let source_db_path = temp.path().join("source.db");
        let destination_db_path = temp.path().join("recovered.db");
        let upload_staging_dir = temp.path().join("upload-staging");
        let download_staging_dir = temp.path().join("download-staging");
        let sqlcipher_key_bytes = [0x58u8; 32];
        let sqlcipher_key = sqlcipher_key_from_bytes(sqlcipher_key_bytes);
        let manifest_key = [0x68u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        let store = SqlCipherMetadataStore::create(
            &source_db_path,
            &sqlcipher_key_bytes,
            Uuid::new_v4(),
            4_194_304,
            false,
        )
        .await
        .expect("manifest database must be created");
        store
            .drop_manifest_meta_table_for_tests()
            .await
            .expect("manifest_meta drop must succeed");
        drop(store);

        upload_manifest_backup(
            &source_db_path,
            &sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &upload_staging_dir,
        )
        .await
        .expect("upload must succeed");

        let result = download_manifest_backup(
            &cloud_transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &destination_db_path,
            &sqlcipher_key,
        )
        .await;

        assert!(matches!(
            result,
            Err(ManifestBackupSyncError::IntegrityCheckFailed)
        ));
        assert!(!destination_db_path.exists());
    }

    #[tokio::test]
    async fn test_download_manifest_backup_wrong_key_returns_integrity_check_failed_and_removes_destination()
     {
        let temp = tempdir().expect("tempdir must succeed");
        let source_db_path = temp.path().join("source.db");
        let destination_db_path = temp.path().join("recovered.db");
        let upload_staging_dir = temp.path().join("upload-staging");
        let download_staging_dir = temp.path().join("download-staging");
        let upload_key_bytes = [0xAAu8; 32];
        let upload_sqlcipher_key = sqlcipher_key_from_bytes(upload_key_bytes);
        let wrong_sqlcipher_key = sqlcipher_key_from_bytes([0xBBu8; 32]);
        let manifest_key = [0xCCu8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        create_manifest_database(&source_db_path, &upload_key_bytes).await;
        upload_manifest_backup(
            &source_db_path,
            &upload_sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &upload_staging_dir,
        )
        .await
        .expect("upload must succeed");

        let result = download_manifest_backup(
            &cloud_transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &destination_db_path,
            &wrong_sqlcipher_key,
        )
        .await;

        assert!(matches!(
            result,
            Err(ManifestBackupSyncError::IntegrityCheckFailed)
        ));
        assert!(!destination_db_path.exists());
    }

    #[tokio::test]
    async fn test_download_manifest_backup_truncated_wire_returns_crypto_failed() {
        let temp = tempdir().expect("tempdir must succeed");
        let destination_db_path = temp.path().join("recovered.db");
        let download_staging_dir = temp.path().join("download-staging");
        let manifest_key = [0x55u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);
        let sqlcipher_key = sqlcipher_key_from_bytes([0u8; 32]);

        upload_raw_remote_blob(
            &cloud_transport,
            temp.path(),
            MANIFEST_BACKUP_BLOB_NAME,
            &[0u8; 10],
        )
        .await;

        let result = download_manifest_backup(
            &cloud_transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &destination_db_path,
            &sqlcipher_key,
        )
        .await;

        assert!(matches!(result, Err(ManifestBackupSyncError::CryptoFailed)));
        assert!(!destination_db_path.exists());
    }

    #[tokio::test]
    async fn test_download_manifest_backup_corrupted_ciphertext_returns_crypto_failed_and_cleans_outputs()
     {
        let temp = tempdir().expect("tempdir must succeed");
        let source_db_path = temp.path().join("source.db");
        let destination_db_path = temp.path().join("recovered.db");
        let upload_staging_dir = temp.path().join("upload-staging");
        let tamper_dir = temp.path().join("tamper");
        let download_staging_dir = temp.path().join("download-staging");
        let sqlcipher_key_bytes = [0x5Au8; 32];
        let sqlcipher_key = sqlcipher_key_from_bytes(sqlcipher_key_bytes);
        let manifest_key = [0x6Au8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        create_manifest_database(&source_db_path, &sqlcipher_key_bytes).await;
        upload_manifest_backup(
            &source_db_path,
            &sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &upload_staging_dir,
        )
        .await
        .expect("upload must succeed");
        ensure_staging_directory(&tamper_dir)
            .await
            .expect("tamper directory must be created");
        let tamper_path = tamper_dir.join("wire.blob");
        cloud_transport
            .download_blob(MANIFEST_BACKUP_BLOB_NAME, &tamper_path)
            .await
            .expect("uploaded wire must be downloadable");
        let mut wire = tokio::fs::read(&tamper_path)
            .await
            .expect("uploaded wire must be readable");
        let tag_index = wire.len() - 1;
        wire[tag_index] ^= 0x01;
        tokio::fs::write(&tamper_path, &wire)
            .await
            .expect("tampered wire must be writable");
        cloud_transport
            .upload_blob(&tamper_path, MANIFEST_BACKUP_BLOB_NAME)
            .await
            .expect("tampered wire upload must succeed");

        let result = download_manifest_backup(
            &cloud_transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &destination_db_path,
            &sqlcipher_key,
        )
        .await;

        assert!(matches!(result, Err(ManifestBackupSyncError::CryptoFailed)));
        assert!(!destination_db_path.exists());
        assert!(
            !download_staging_dir
                .join(MANIFEST_BACKUP_DOWNLOAD_STAGING_FILE_NAME)
                .exists()
        );
    }

    #[tokio::test]
    async fn test_download_manifest_backup_destination_exists_returns_db_persist_io_without_touching_cloud()
     {
        let temp = tempdir().expect("tempdir must succeed");
        let destination_db_path = temp.path().join("already-present.db");
        let download_staging_dir = temp.path().join("download-staging");
        let manifest_key = [0x56u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);
        let sqlcipher_key = sqlcipher_key_from_bytes([0u8; 32]);
        tokio::fs::write(&destination_db_path, b"existing")
            .await
            .expect("destination seed file must be written");

        let result = download_manifest_backup(
            &cloud_transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &destination_db_path,
            &sqlcipher_key,
        )
        .await;

        assert!(matches!(
            result,
            Err(ManifestBackupSyncError::DbPersistIo(message)) if message == "destination exists"
        ));
        let destination_contents = tokio::fs::read(&destination_db_path)
            .await
            .expect("destination file must remain present");
        assert_eq!(destination_contents, b"existing");
    }

    #[tokio::test]
    async fn test_download_manifest_backup_transport_not_found_returns_transport_error_and_no_partial_files()
     {
        let temp = tempdir().expect("tempdir must succeed");
        let destination_db_path = temp.path().join("recovered.db");
        let download_staging_dir = temp.path().join("download-staging");
        let manifest_key = [0x57u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);
        let sqlcipher_key = sqlcipher_key_from_bytes([0u8; 32]);

        let result = download_manifest_backup(
            &cloud_transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &destination_db_path,
            &sqlcipher_key,
        )
        .await;

        assert!(matches!(
            result,
            Err(ManifestBackupSyncError::Transport(
                CloudTransportError::NotFound
            ))
        ));
        assert!(!destination_db_path.exists());
        assert!(
            !download_staging_dir
                .join(MANIFEST_BACKUP_DOWNLOAD_STAGING_FILE_NAME)
                .exists()
        );
    }

    #[tokio::test]
    async fn test_upload_manifest_backup_missing_source_db_returns_vacuum() {
        let temp = tempdir().expect("tempdir must succeed");
        let missing_db_path = temp.path().join("missing-dir").join("missing.db");
        let staging_dir = temp.path().join("staging");
        let sqlcipher_key = sqlcipher_key_from_bytes([0x48u8; 32]);
        let manifest_key = [0x58u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        let result = upload_manifest_backup(
            &missing_db_path,
            &sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &staging_dir,
        )
        .await;

        assert!(matches!(result, Err(ManifestBackupSyncError::Vacuum(_))));
    }

    #[tokio::test]
    async fn test_upload_manifest_backup_invalid_staging_directory_returns_staging_io() {
        let temp = tempdir().expect("tempdir must succeed");
        let source_db_path = temp.path().join("source.db");
        let staging_path_that_is_file = temp.path().join("not-a-directory");
        let sqlcipher_key_bytes = [0x49u8; 32];
        let sqlcipher_key = sqlcipher_key_from_bytes(sqlcipher_key_bytes);
        let manifest_key = [0x59u8; 32];
        let cloud_transport = MockCloudTransport::new();
        let vault_id = VaultId::new([0x11u8; 16]);

        create_manifest_database(&source_db_path, &sqlcipher_key_bytes).await;
        tokio::fs::write(&staging_path_that_is_file, b"seed")
            .await
            .expect("seed file must be created");

        let result = upload_manifest_backup(
            &source_db_path,
            &sqlcipher_key,
            &manifest_key,
            &vault_id,
            &cloud_transport,
            &staging_path_that_is_file,
        )
        .await;

        assert!(matches!(result, Err(ManifestBackupSyncError::StagingIo(_))));
    }

    #[test]
    fn test_manifest_backup_sync_error_export_read_variant_formats_expected_message() {
        let error = ManifestBackupSyncError::ExportRead("io error".to_owned());
        assert_eq!(error.to_string(), "manifest export read failed: io error");
    }

    /// A [`CloudTransport`] that returns `Ok(())` for every call without
    /// touching the filesystem. Simulates rclone backends that exit 0 without
    /// creating the local destination file when the remote blob is absent.
    struct SilentOkCloudTransport;

    #[async_trait::async_trait]
    impl CloudTransport for SilentOkCloudTransport {
        async fn upload_blob(
            &self,
            _local_path: &std::path::Path,
            _remote_path: &str,
        ) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn download_blob(
            &self,
            _remote_path: &str,
            _local_path: &std::path::Path,
        ) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn delete_for_good(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn move_to_trash(&self, _remote_path: &str) -> Result<(), CloudTransportError> {
            Ok(())
        }

        async fn look_up(
            &self,
            _: &[String],
        ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
            Ok(HashMap::new())
        }

        async fn list_blobs(
            &self,
            _remote_prefix: &str,
        ) -> Result<Vec<String>, CloudTransportError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn test_download_manifest_backup_download_ok_but_no_file_returns_not_found() {
        let temp = tempdir().expect("tempdir must succeed");
        let destination_db_path = temp.path().join("recovered.db");
        let download_staging_dir = temp.path().join("download-staging");
        let manifest_key = [0x57u8; 32];
        let transport = SilentOkCloudTransport;
        let vault_id = VaultId::new([0x11u8; 16]);
        let sqlcipher_key = sqlcipher_key_from_bytes([0u8; 32]);

        let result = download_manifest_backup(
            &transport,
            &download_staging_dir,
            &manifest_key,
            &vault_id,
            &destination_db_path,
            &sqlcipher_key,
        )
        .await;

        assert!(matches!(
            result,
            Err(ManifestBackupSyncError::Transport(
                CloudTransportError::NotFound
            ))
        ));
        assert!(!destination_db_path.exists());
        assert!(
            !download_staging_dir
                .join(MANIFEST_BACKUP_DOWNLOAD_STAGING_FILE_NAME)
                .exists()
        );
    }

    /// The check before a sync downloads the manifest to a temporary file. If it wrote there, a full
    /// disk or a crash could make a newer manifest look like a damaged one, and a sync replaces those.
    #[tokio::test]
    async fn test_download_manifest_backup_changes_nothing_in_the_copy() {
        let directory = tempdir().unwrap();
        let sqlcipher_key = [0x51; 32];
        let manifest_key = [0x52; 32];
        let vault_id = VaultId::from_uuid(Uuid::new_v4());
        let database = directory.path().join("vault.db");
        create_manifest_database(&database, &sqlcipher_key).await;
        let cloud = MockCloudTransport::new();
        let staging = directory.path().join("staging");
        let uploaded_checksum = upload_manifest_backup(
            &database,
            &sqlcipher_key_from_bytes(sqlcipher_key),
            &manifest_key,
            &vault_id,
            &cloud,
            &staging,
        )
        .await
        .unwrap();
        let wire = download_encrypted_manifest(MANIFEST_BACKUP_BLOB_NAME, &cloud, &staging)
            .await
            .unwrap();
        let sent = decrypt_manifest_backup(&wire, &manifest_key, &vault_id).unwrap();

        let copy = directory.path().join("copy.db");
        let checksum = download_manifest_backup(
            &cloud,
            &staging,
            &manifest_key,
            &vault_id,
            &copy,
            &sqlcipher_key_from_bytes(sqlcipher_key),
        )
        .await
        .unwrap();

        assert_eq!(checksum, uploaded_checksum);
        assert!(
            std::fs::read(&copy).unwrap() == *sent,
            "the copy must be what was sent"
        );
    }

    /// Virus scanners open new files. The list is fine then, so the app may not go on without it.
    #[cfg(windows)]
    #[tokio::test]
    async fn test_verify_manifest_database_integrity_of_a_file_in_use_is_not_damage() {
        const NOTHING: u32 = 0;
        let directory = tempdir().unwrap();
        let path = directory.path().join("manifest.db");
        create_manifest_database(&path, &[7; 32]).await;
        let key = sqlcipher_key_from_bytes([7; 32]);
        let scanner = crate::auth::ceremonies::test_support::hold_open(&path, NOTHING);

        let result = verify_manifest_database_integrity(&path, &key);

        assert!(
            matches!(result, Err(ManifestBackupSyncError::DbPersistIo(_))),
            "{result:?}"
        );
        drop(scanner);
        verify_manifest_database_integrity(&path, &key).unwrap();
    }
}
