//! Replaces the keys of the copy in a storage folder, so that the copy can be opened wherever it stops.
//!
//! The header has the salt, and the manifest backup can only be decrypted with the keys that come from
//! it. After a key change both must be replaced, but only one file can be replaced at a time. So the new
//! manifest is first sent under a name of its own, as the *next* manifest:
//!
//! 1. The next manifest. The old header still fits the usual manifest.
//! 2. The new header. It fits the next manifest.
//! 3. The usual manifest. It fits the new header, also for versions that don't know the next one.
//! 4. The next manifest is removed.
//!
//! [`download_manifest_for_header`] reads such a copy: it tries the usual manifest, and then the next
//! one that belongs to the header.

use std::path::Path;

use zeroize::Zeroizing;

use super::folder_check::{
    FolderContents, ManifestContents, StoredCopy, check_folder_before_writing, replaced_salts,
};
use super::manifest_backup::{
    MANIFEST_BACKUP_BLOB_NAME, ManifestBackupSyncError, checksum_of, download_encrypted_manifest,
    download_manifest_backup, open_encrypted_manifest, refuse_existing_database,
    upload_manifest_backup, upload_manifest_to,
};
use super::old_versions::remove_old_lists;
use super::sync::{PENDING_POST_RECOVERY_PUSH_META_KEY, SyncError, conflict_with};
use super::vault_header::VaultHeader;
use super::vault_header_io::upload_vault_header;
use super::{CloudTransport, CloudTransportError};
use crate::crypto::{ManifestKey, SqlcipherKey, VaultId};
use crate::storage::metadata_store::MetadataStore;
use crate::storage::sqlcipher::SqlCipherMetadataStore;

/// Folder with the manifest backups, relative to the vault's own folder in the cloud.
pub(super) const MANIFEST_FOLDER: &str = "manifest/";
const NEXT_MANIFEST_PREFIX: &str = "manifest/manifest-backup-";
const NEXT_MANIFEST_SUFFIX: &str = ".blob";
/// Length of the part of the name that tells the keys apart.
const NEXT_MANIFEST_ID_LENGTH: usize = 16;

/// Path of the next manifest that belongs to the header with this salt.
///
/// Each salt has its own, so a second key change can't replace the one that the header in the storage
/// still needs. The name has a hash and not the salt, because the salt of replaced keys should not be
/// left behind: it is what a known old password needs to become a key.
fn next_manifest_path(argon2_salt: &str) -> String {
    let hash = blake3::hash(argon2_salt.as_bytes()).to_hex();
    let id = &hash[..NEXT_MANIFEST_ID_LENGTH];
    format!("{NEXT_MANIFEST_PREFIX}{id}{NEXT_MANIFEST_SUFFIX}")
}

/// Returns whether `remote_path` is one from [`next_manifest_path`], and not a file from the user.
pub(super) fn is_next_manifest(remote_path: &str) -> bool {
    remote_path
        .strip_prefix(NEXT_MANIFEST_PREFIX)
        .and_then(|rest| rest.strip_suffix(NEXT_MANIFEST_SUFFIX))
        .is_some_and(|id| {
            id.len() == NEXT_MANIFEST_ID_LENGTH && id.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// Which manifest backup a copy was opened with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchedManifest {
    /// The usual one.
    Usual {
        /// Checksum of the encrypted file.
        checksum: String,
    },
    /// The next one: the storage hasn't got everything with the new keys yet.
    Next {
        /// Checksum of the usual one, if there is any. It couldn't be opened.
        usual_checksum: Option<String>,
    },
}

impl FetchedManifest {
    /// Returns the checksum of the usual manifest in the same storage.
    pub(crate) fn usual_checksum(&self) -> Option<&str> {
        match self {
            Self::Usual { checksum } => Some(checksum),
            Self::Next { usual_checksum } => usual_checksum.as_deref(),
        }
    }
}

/// Returns whether the error means that a manifest is missing, or has other keys, or is damaged. The
/// other errors say nothing about the manifest.
fn cannot_be_opened(error: &ManifestBackupSyncError) -> bool {
    matches!(
        error,
        ManifestBackupSyncError::CryptoFailed
            | ManifestBackupSyncError::IntegrityCheckFailed
            | ManifestBackupSyncError::Transport(CloudTransportError::NotFound)
    )
}

/// Downloads the manifest backup that fits the header with `argon2_salt`, like
/// [`download_manifest_backup`].
///
/// Only call it with the salt of the header that is in the storage. The next manifest of another
/// header can be older than the usual one.
///
/// # Errors
///
/// If neither can be opened, the error is the one of the usual manifest. If the next one can't be
/// reached, it is that error: the copy may be fine then.
pub async fn download_manifest_for_header(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
    argon2_salt: &str,
    destination_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
) -> Result<FetchedManifest, ManifestBackupSyncError> {
    refuse_existing_database(destination_db_path).await?;
    let mut usual_checksum = None;
    let usual =
        download_encrypted_manifest(MANIFEST_BACKUP_BLOB_NAME, cloud_transport, staging_dir);
    let usual_error = match usual.await {
        Ok(wire) => {
            let checksum = checksum_of(&wire);
            let opened = open_encrypted_manifest(
                &wire,
                manifest_key,
                vault_id,
                destination_db_path,
                sqlcipher_key,
            );
            match opened.await {
                Ok(()) => return Ok(FetchedManifest::Usual { checksum }),
                Err(error) => {
                    usual_checksum = Some(checksum);
                    error
                }
            }
        }
        Err(error) => error,
    };
    if !cannot_be_opened(&usual_error) {
        return Err(usual_error);
    }

    let next_path = next_manifest_path(argon2_salt);
    let next = match download_encrypted_manifest(&next_path, cloud_transport, staging_dir).await {
        Ok(wire) => {
            open_encrypted_manifest(
                &wire,
                manifest_key,
                vault_id,
                destination_db_path,
                sqlcipher_key,
            )
            .await
        }
        Err(error) => Err(error),
    };
    match next {
        Ok(()) => Ok(FetchedManifest::Next { usual_checksum }),
        Err(error) if cannot_be_opened(&error) => Err(usual_error),
        Err(error) => Err(error),
    }
}

/// Downloads the manifest that a pull puts in place of the one on this device. `stored_copy` is what
/// [`check_folder_before_writing`] has found.
///
/// The next manifest is only used if it is newer than the vault here. It is when another device with
/// the same keys has started to replace a copy with other keys. Otherwise it is usually from this
/// device, and would undo what has changed here since.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn download_manifest_to_pull(
    stored_copy: &StoredCopy,
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    manifest_key: &[u8; 32],
    vault_id: &VaultId,
    argon2_salt: &str,
    destination_db_path: &Path,
    sqlcipher_key: &SqlcipherKey,
) -> Result<FetchedManifest, ManifestBackupSyncError> {
    if let ManifestContents::Newer(state) = &stored_copy.manifest
        && matches!(state.manifest, FetchedManifest::Next { .. })
    {
        return download_manifest_for_header(
            cloud_transport,
            staging_dir,
            manifest_key,
            vault_id,
            argon2_salt,
            destination_db_path,
            sqlcipher_key,
        )
        .await;
    }
    download_manifest_backup(
        cloud_transport,
        staging_dir,
        manifest_key,
        vault_id,
        destination_db_path,
        sqlcipher_key,
    )
    .await
    .map(|checksum| FetchedManifest::Usual { checksum })
}

/// The vault on this computer, as it is sent to a storage folder.
#[derive(Clone, Copy)]
pub(crate) struct VaultToSend<'a> {
    pub(crate) vault_db_path: &'a Path,
    pub(crate) sqlcipher_key: &'a SqlcipherKey,
    pub(crate) manifest_key: &'a ManifestKey,
    pub(crate) vault_id: &'a VaultId,
    pub(crate) vault_header: &'a VaultHeader,
    pub(crate) staging_dir: &'a Path,
}

impl VaultToSend<'_> {
    fn manifest_key_bytes(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.manifest_key.with_exposed(|bytes| *bytes))
    }

    /// Sends the usual manifest, and returns its checksum.
    pub(crate) async fn send_manifest(
        &self,
        cloud_transport: &dyn CloudTransport,
    ) -> Result<String, ManifestBackupSyncError> {
        upload_manifest_backup(
            self.vault_db_path,
            self.sqlcipher_key,
            &self.manifest_key_bytes(),
            self.vault_id,
            cloud_transport,
            self.staging_dir,
        )
        .await
    }

    async fn send_next_manifest(
        &self,
        cloud_transport: &dyn CloudTransport,
    ) -> Result<(), SyncError> {
        upload_manifest_to(
            &next_manifest_path(&self.vault_header.argon2_salt),
            self.vault_db_path,
            self.sqlcipher_key,
            &self.manifest_key_bytes(),
            self.vault_id,
            cloud_transport,
            self.staging_dir,
        )
        .await
        .map(|_| ())
        .map_err(|source| SyncError::PushManifestBackupFailed { source })
    }

    async fn send_header(&self, cloud_transport: &dyn CloudTransport) -> Result<(), SyncError> {
        upload_vault_header(self.vault_header, cloud_transport, self.staging_dir)
            .await
            .map_err(|source| SyncError::VaultHeaderUploadFailed { source })
    }

    /// Gives the storage of the vault the current keys, and stops devices with the old ones. The usual
    /// manifest must follow, and then [`remove_next_manifests`].
    ///
    /// Call it after [`check_folder_before_writing`]. The vault notes first that the storage isn't
    /// complete until the rest has followed.
    ///
    /// # Errors
    ///
    /// The same as from that check, because it is done again before the header is sent. Newer files with
    /// the current keys are [`SyncError::Conflict`].
    pub(crate) async fn replace_keys(
        &self,
        cloud_transport: &dyn CloudTransport,
        metadata_store: &SqlCipherMetadataStore,
    ) -> Result<(), SyncError> {
        metadata_store
            .set_meta(PENDING_POST_RECOVERY_PUSH_META_KEY, "1")
            .await?;
        self.send_next_manifest(cloud_transport).await?;
        // A large manifest takes a while. Another device can have synced meanwhile, and the new header
        // and manifest would hide what it sent.
        let stored_copy = check_folder_before_writing(
            cloud_transport,
            self.staging_dir,
            self.vault_header,
            metadata_store,
            self.manifest_key,
            self.sqlcipher_key,
        )
        .await?;
        if let ManifestContents::Newer(cloud_state) = &stored_copy.manifest {
            // The usual one of the other device opens, so the older one from here isn't needed.
            if matches!(cloud_state.manifest, FetchedManifest::Usual { .. }) {
                remove_next_manifests(cloud_transport, self.vault_header, metadata_store).await;
            }
            return Err(conflict_with(cloud_state, metadata_store).await?);
        }
        self.send_header(cloud_transport).await
    }

    /// Like [`Self::replace_keys`], for a backup or a folder that the vault is moved to.
    ///
    /// Nobody adds files to such a folder on their own, so it isn't checked again.
    pub(crate) async fn replace_keys_in_backup(
        &self,
        backup_transport: &dyn CloudTransport,
    ) -> Result<(), SyncError> {
        self.send_next_manifest(backup_transport).await?;
        self.send_header(backup_transport).await
    }

    /// Sends the manifest and the header to a folder that the vault is moved to, which has
    /// `folder_contents`.
    pub(crate) async fn send_to_new_folder(
        &self,
        cloud_transport: &dyn CloudTransport,
        folder_contents: FolderContents,
        metadata_store: &SqlCipherMetadataStore,
    ) -> Result<(), SyncError> {
        if folder_contents == FolderContents::ReplacedKeys {
            self.replace_keys_in_backup(cloud_transport).await?;
        }
        self.send_manifest(cloud_transport)
            .await
            .map_err(|source| SyncError::PushManifestBackupFailed { source })?;
        self.send_header(cloud_transport).await?;
        remove_next_manifests(cloud_transport, self.vault_header, metadata_store).await;
        remove_old_lists(cloud_transport).await;
        Ok(())
    }
}

/// Removes the next manifests of the keys that this vault has or had.
///
/// Call it when the header and the usual manifest in the storage fit each other. A failure is only
/// logged, because every sync and every backup calls it, so the next one tries again. One of unknown
/// keys stays: another device can be changing the keys at this moment, and its header may need it.
pub(crate) async fn remove_next_manifests(
    cloud_transport: &dyn CloudTransport,
    vault_header: &VaultHeader,
    metadata_store: &SqlCipherMetadataStore,
) {
    let mut salts = match replaced_salts(metadata_store).await {
        Ok(salts) => salts,
        Err(error) => {
            tracing::warn!(?error, "could not read the salts of finished key changes");
            return;
        }
    };
    salts.push(vault_header.argon2_salt.clone());
    let known_paths: Vec<String> = salts.iter().map(|salt| next_manifest_path(salt)).collect();
    remove_manifests(cloud_transport, |path| {
        known_paths.iter().any(|known| known == path)
    })
    .await;
}

/// Removes every next manifest, for when the vault is deleted from the storage. Returns whether none is
/// left.
pub(super) async fn remove_all_next_manifests(cloud_transport: &dyn CloudTransport) -> bool {
    remove_manifests(cloud_transport, is_next_manifest).await
}

/// Removes the manifests with such a path, and returns whether none of them is left.
async fn remove_manifests(
    cloud_transport: &dyn CloudTransport,
    is_removed: impl Fn(&str) -> bool,
) -> bool {
    let paths = match cloud_transport.list_blobs(MANIFEST_FOLDER).await {
        Ok(paths) => paths,
        Err(CloudTransportError::NotFound) => return true,
        Err(error) => {
            tracing::warn!(error = %error, "could not look for manifests of finished key changes");
            return false;
        }
    };
    let mut none_left = true;
    for path in paths.iter().filter(|path| is_removed(path)) {
        match cloud_transport.delete_for_good(path).await {
            Ok(()) | Err(CloudTransportError::NotFound) => {}
            Err(error) => {
                tracing::warn!(error = %error, "could not remove the manifest of a finished key change");
                none_left = false;
            }
        }
    }
    none_left
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
    use crate::storage::cloud::{VAULT_HEADER_BLOB_NAME, delete_vault_from_cloud};

    /// A cloud with one small file at each path.
    async fn cloud_with(paths: &[&str]) -> MockCloudTransport {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("file");
        std::fs::write(&file, b"contents").unwrap();
        let cloud = MockCloudTransport::new();
        for path in paths {
            cloud.upload_blob(&file, path).await.unwrap();
        }
        cloud
    }

    #[test]
    fn test_next_manifest_path_differs_for_each_salt_and_does_not_show_it() {
        let salt = "ERERERERERERERERERERERERERERERERERERERERERE=";
        let path = next_manifest_path(salt);
        assert!(is_next_manifest(&path));
        assert_ne!(path, next_manifest_path("another salt"));
        assert!(!path.contains(&salt[..8]));
        assert!(super::super::remote_path::validate_remote_path(&path).is_ok());
    }

    /// Files that the user has put there must stay.
    #[tokio::test]
    async fn test_remove_all_next_manifests_only_removes_what_the_app_made() {
        let kept = [
            "manifest/manifest-backup-2026.blob",
            "manifest/manifest-backup-0123456789abcdef.blob.old",
            "manifest/manifest-backup-my-old-copy-1234.blob",
            MANIFEST_BACKUP_BLOB_NAME,
        ];
        let [first, second] = ["first", "second"].map(next_manifest_path);
        let mut paths = kept.to_vec();
        paths.extend([first.as_str(), second.as_str()]);
        let cloud = cloud_with(&paths).await;
        cloud
            .inject_failure(&first, CloudTransportErrorKind::Timeout)
            .await;

        assert!(!remove_all_next_manifests(&cloud).await, "one is left");
        assert!(remove_all_next_manifests(&cloud).await);

        let mut left = cloud.list_blobs("").await.unwrap();
        let mut kept = kept.map(str::to_owned).to_vec();
        left.sort_unstable();
        kept.sort_unstable();
        assert_eq!(left, kept);
    }

    #[tokio::test]
    async fn test_remove_all_next_manifests_reports_a_folder_that_cannot_be_listed() {
        let cloud = cloud_with(&[MANIFEST_BACKUP_BLOB_NAME]).await;
        for (kind, expected) in [
            (CloudTransportErrorKind::Timeout, false),
            (CloudTransportErrorKind::NotFound, true),
        ] {
            cloud.inject_failure(MANIFEST_FOLDER, kind).await;
            assert_eq!(remove_all_next_manifests(&cloud).await, expected);
        }
    }

    #[tokio::test]
    async fn test_delete_vault_from_cloud_also_removes_the_next_manifest() {
        let next_manifest = next_manifest_path("salt");
        let cloud = cloud_with(&[
            MANIFEST_BACKUP_BLOB_NAME,
            VAULT_HEADER_BLOB_NAME,
            &next_manifest,
        ])
        .await;

        let report = delete_vault_from_cloud(&cloud).await.unwrap();

        assert!(report.manifest_backup_deleted);
        assert!(cloud.list_blobs("").await.unwrap().is_empty());
    }
}
