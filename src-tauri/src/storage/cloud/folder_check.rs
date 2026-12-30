//! Checks what a storage folder holds before anything is written to it.
//!
//! Every new password, key file or recovery gives the vault a new Argon2id salt. The header in the
//! folder has the salt of the keys that were used there, so it shows which keys a copy of the vault
//! has, also when this device can't decrypt it.
//!
//! The keys don't show if a copy is newer than what this device knows. So the vault also remembers which
//! copy it saw last in its storage.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::key_upload::FetchedManifest;
use super::manifest_backup::{MANIFEST_BACKUP_BLOB_NAME, read_manifest_checksum};
use super::sync::{
    CloudSnapshotState, PENDING_POST_RECOVERY_PUSH_META_KEY, SyncError, read_cloud_snapshot_state,
    read_required_u64_meta,
};
use super::vault_header::{VaultHeader, VaultHeaderTrustPolicy};
use super::vault_header_io::{VAULT_HEADER_BLOB_NAME, VaultHeaderSyncError, download_vault_header};
use super::{CloudTransport, CloudTransportError};
use crate::crypto::{ManifestKey, SqlcipherKey, VaultId};
use crate::storage::error::StorageError;
use crate::storage::metadata_store::MetadataStore;
use crate::storage::sqlcipher::SqlCipherMetadataStore;
use crate::storage::staging::ensure_staging_directory;

/// `manifest_meta` key with the salts that this vault had earlier, separated by commas.
///
/// A folder with one of them is older than this copy of the vault, so it may be replaced. An
/// unknown salt is most likely from another device, but not always: versions up to 0.1.10 changed
/// the keys without saving the old salt. So the user has to decide then. The list is part of the
/// database, so a device that fetches the vault gets it too.
const REPLACED_SALTS_META_KEY: &str = "replaced_argon2_salts";

/// `manifest_meta` key with the checksum of the manifest backup that this device last sent to the
/// storage of the vault, or read there.
///
/// If the one there has old keys and is another one, a device with those keys has synced since then.
/// It can have files that this device doesn't know. The value is missing after versions up to 0.1.10,
/// and when the vault has just got another storage.
///
/// If there is a value, but neither a header nor a manifest backup in the storage, the storage was emptied. The
/// vault's folder can be in the trash, moved or renamed, or its drive isn't connected. rclone makes a new, empty
/// folder then, and a list there would name files that are gone. So nothing may be written until the folder is
/// back, or until the user chooses another storage. If only one of the two is missing, the next sync sends it
/// again.
const LAST_SEEN_MANIFEST_META_KEY: &str = "last_seen_manifest";

/// What a storage folder holds, judged by the vault header in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FolderContents {
    /// There is no vault header.
    Empty,
    /// This vault, with the keys it has now.
    CurrentKeys,
    /// This vault, with keys that it had earlier.
    ReplacedKeys,
    /// This vault, with keys that this device never had.
    UnknownKeys,
    /// Another vault.
    AnotherVault,
    /// The header can't be understood.
    DamagedHeader,
}

/// What the manifest backup in the storage of a vault holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManifestContents {
    /// There is no manifest backup.
    Missing,
    /// It has the vault's current keys, and nothing that this device hasn't seen.
    Known,
    /// It has the vault's current keys, but another device has synced since this one last did.
    Newer(CloudSnapshotState),
    /// It has other keys, or it is damaged.
    Unreadable,
}

/// The copy of the vault in its storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredCopy {
    pub(crate) header: FolderContents,
    pub(crate) manifest: ManifestContents,
}

impl StoredCopy {
    /// Returns whether a new header with the vault's current keys would fit the rest of the copy.
    pub(crate) fn fits_current_keys(&self) -> bool {
        self.header != FolderContents::ReplacedKeys && self.manifest != ManifestContents::Unreadable
    }
}

/// Saves that the vault no longer uses these salts, and that the cloud needs the new keys.
///
/// Belongs in the transaction that changes the keys. After that, the upload of the new keys can stop
/// at any moment, for example because the vault is locked.
pub(crate) fn note_key_change(
    conn: &Connection,
    replaced_salts: &[String],
) -> Result<(), StorageError> {
    let mut salts: Option<String> = conn
        .query_row(
            "SELECT value FROM manifest_meta WHERE key = ?1",
            params![REPLACED_SALTS_META_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(StorageError::from_rusqlite)?;
    for salt in replaced_salts {
        salts = Some(with_salt(salts, salt));
    }
    for (key, value) in [
        (REPLACED_SALTS_META_KEY, salts.as_deref()),
        (PENDING_POST_RECOVERY_PUSH_META_KEY, Some("1")),
    ] {
        conn.execute(
            "INSERT INTO manifest_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value.unwrap_or_default()],
        )
        .map_err(StorageError::from_rusqlite)?;
    }
    Ok(())
}

/// Saves that the vault no longer uses `salt`, when the keys have already changed.
///
/// For a change that versions up to 0.1.10 made without saving it.
pub(crate) async fn remember_replaced_salt(
    metadata_store: &SqlCipherMetadataStore,
    salt: &str,
) -> Result<(), StorageError> {
    let salts = metadata_store.get_meta(REPLACED_SALTS_META_KEY).await?;
    metadata_store
        .set_meta(REPLACED_SALTS_META_KEY, &with_salt(salts, salt))
        .await
}

/// Saves in the database of a vault that has just been fetched which copy it is, and whether the cloud
/// has everything with the vault's current keys.
///
/// What the database says about that itself can be wrong. The manifest is made before its upload is
/// done, so after a key change the usual one still says that the cloud needs the new keys. The next one
/// means that the change isn't finished, so that a sync on this device does it. But in a backup it
/// doesn't say so, if the storage of the vault had the new keys first. In a backup it also names the
/// wrong copy, so the usual manifest is remembered even if it couldn't be opened: the header was only
/// put there after a check that nothing gets lost.
pub(crate) async fn note_fetched_copy(
    metadata_store: &SqlCipherMetadataStore,
    fetched: &FetchedManifest,
) {
    // Empty if there is no usual one. What the database says is about the storage that it was sent to.
    remember_seen_manifest(metadata_store, fetched.usual_checksum().unwrap_or_default()).await;
    let needs_new_keys = match fetched {
        FetchedManifest::Usual { .. } => "0",
        FetchedManifest::Next { .. } => "1",
    };
    if let Err(error) = metadata_store
        .set_meta(PENDING_POST_RECOVERY_PUSH_META_KEY, needs_new_keys)
        .await
    {
        tracing::warn!(
            ?error,
            "Failed to note whether the cloud has the current keys"
        );
    }
}

/// Saves which manifest backup this device has just sent to the storage of the vault, or read there.
///
/// A failure is only logged: later the app may stop and ask, but it replaces nothing by mistake.
pub(crate) async fn remember_seen_manifest(
    metadata_store: &SqlCipherMetadataStore,
    manifest_checksum: &str,
) {
    if let Err(error) = metadata_store
        .set_meta(LAST_SEEN_MANIFEST_META_KEY, manifest_checksum)
        .await
    {
        tracing::warn!(?error, "Failed to save which copy the cloud has");
    }
}

/// Forgets which manifest backup this device saw last, because the vault gets another storage. That
/// one can be empty or an old backup, and the user has chosen it.
///
/// Belongs in the transaction that changes the storage. If that fails, the protection must stay.
pub(crate) fn forget_seen_manifest(conn: &Connection) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM manifest_meta WHERE key = ?1",
        params![LAST_SEEN_MANIFEST_META_KEY],
    )
    .map_err(StorageError::from_rusqlite)?;
    Ok(())
}

/// Adds `salt` to the list, if it isn't there yet.
fn with_salt(salts: Option<String>, salt: &str) -> String {
    match salts {
        Some(salts) if salts.split(',').any(|known| known == salt) => salts,
        Some(salts) if !salts.is_empty() => format!("{salts},{salt}"),
        _ => salt.to_owned(),
    }
}

/// Returns the salts that the vault had earlier.
pub(super) async fn replaced_salts(
    metadata_store: &SqlCipherMetadataStore,
) -> Result<Vec<String>, StorageError> {
    let salts = metadata_store.get_meta(REPLACED_SALTS_META_KEY).await?;
    Ok(salts
        .unwrap_or_default()
        .split(',')
        .filter(|salt| !salt.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Reads what the folder holds, compared with the vault that `vault_header` and `metadata_store`
/// belong to.
///
/// # Errors
///
/// Every error means that the folder couldn't be checked. A damaged header is not an error.
async fn read_folder_contents(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    vault_header: &VaultHeader,
    metadata_store: &SqlCipherMetadataStore,
) -> Result<FolderContents, SyncError> {
    ensure_staging_directory(staging_dir).await?;
    let found = match download_vault_header(
        cloud_transport,
        staging_dir,
        VaultHeaderTrustPolicy::Bootstrap,
    )
    .await
    {
        Ok(found) => found,
        Err(VaultHeaderSyncError::Transport(CloudTransportError::NotFound)) => {
            return Ok(FolderContents::Empty);
        }
        Err(VaultHeaderSyncError::Transport(source)) => {
            return Err(SyncError::Transport { source });
        }
        Err(
            error @ (VaultHeaderSyncError::DeserialiseFailed | VaultHeaderSyncError::Validation(_)),
        ) => {
            tracing::warn!(error = %error, "the vault header in the folder is damaged");
            return Ok(FolderContents::DamagedHeader);
        }
        Err(error) => return Err(SyncError::Io(std::io::Error::other(error.to_string()))),
    };
    Ok(if found.vault_id != vault_header.vault_id {
        FolderContents::AnotherVault
    } else if found.argon2_salt == vault_header.argon2_salt {
        FolderContents::CurrentKeys
    } else if replaced_salts(metadata_store)
        .await?
        .contains(&found.argon2_salt)
    {
        FolderContents::ReplacedKeys
    } else {
        FolderContents::UnknownKeys
    })
}

/// Reads what the manifest backup in the folder holds, and remembers it as seen if it has nothing new.
///
/// The next manifest of a key change only counts if the header in the folder has the same keys. With
/// another header, the usual one is what others read, and it can have files that this device doesn't
/// know.
async fn read_manifest_contents(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    header_in_folder: FolderContents,
    vault_header: &VaultHeader,
    metadata_store: &SqlCipherMetadataStore,
    manifest_key: &ManifestKey,
    sqlcipher_key: &SqlcipherKey,
) -> Result<ManifestContents, SyncError> {
    let vault_id = Uuid::parse_str(&vault_header.vault_id)
        .map(VaultId::from_uuid)
        .map_err(|_| StorageError::Database("invalid vault_id in vault header".to_owned()))?;
    let found = read_cloud_snapshot_state(
        cloud_transport,
        staging_dir,
        manifest_key,
        &vault_id,
        (header_in_folder == FolderContents::CurrentKeys)
            .then_some(vault_header.argon2_salt.as_str()),
        sqlcipher_key,
    )
    .await;
    let state = match found {
        Ok(Some(state)) => state,
        Ok(None) => return Ok(ManifestContents::Missing),
        Err(SyncError::CloudManifestUnreadable { .. }) => return Ok(ManifestContents::Unreadable),
        Err(error) => return Err(error),
    };
    let is_newer = match &state.history {
        Some(history) => !metadata_store.list_history().await?.includes(history),
        // From version 0.1.10 or older.
        None => {
            state.snapshot_counter
                > read_required_u64_meta(metadata_store, "snapshot_counter").await?
        }
    };
    if is_newer {
        return Ok(ManifestContents::Newer(state));
    }
    if let FetchedManifest::Usual { checksum } = &state.manifest {
        remember_seen_manifest(metadata_store, checksum).await;
    }
    Ok(ManifestContents::Known)
}

/// Returns the checksum of the manifest backup that this device saw last in the storage of the vault. `None`
/// if it never saw one there.
async fn last_seen_manifest(
    metadata_store: &dyn MetadataStore,
) -> Result<Option<String>, StorageError> {
    let checksum = metadata_store.get_meta(LAST_SEEN_MANIFEST_META_KEY).await?;
    Ok(checksum.filter(|checksum| !checksum.is_empty()))
}

/// Returns whether the vault was in its storage before, and nothing of it is there now, see
/// [`check_folder_before_writing`]. Quicker than that, for whoever sends files but no list.
pub(crate) async fn is_storage_emptied(
    cloud_transport: &dyn CloudTransport,
    metadata_store: &dyn MetadataStore,
) -> Result<bool, SyncError> {
    if last_seen_manifest(metadata_store).await?.is_none() {
        return Ok(false);
    }
    let paths = [VAULT_HEADER_BLOB_NAME, MANIFEST_BACKUP_BLOB_NAME].map(str::to_owned);
    let found = cloud_transport
        .look_up(&paths)
        .await
        .map_err(|source| SyncError::Transport { source })?;
    Ok(found.is_empty())
}

/// Returns whether the manifest backup in the folder is still the one that this device saw last, or
/// if that isn't known.
async fn is_last_seen_manifest(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    metadata_store: &SqlCipherMetadataStore,
) -> Result<bool, SyncError> {
    match last_seen_manifest(metadata_store).await? {
        Some(last_seen) => {
            Ok(read_manifest_checksum(cloud_transport, staging_dir).await? == last_seen)
        }
        None => Ok(true),
    }
}

/// Fails if writing to the folder could overwrite another vault, or a copy of this one with keys or
/// files that this device doesn't know, or if that can't be checked. Otherwise returns the copy there.
///
/// Also fails if the vault was in the storage before, and nothing of it is there now
/// ([`SyncError::StorageEmptied`]).
///
/// Call it before anything is written to the storage of the vault. Newer files with the current keys
/// are not an error, see [`ManifestContents::Newer`]. A header that is damaged or missing is accepted,
/// because writing a new one repairs it, and because that is how the user chooses the copy on this
/// device.
pub(crate) async fn check_folder_before_writing(
    cloud_transport: &dyn CloudTransport,
    staging_dir: &Path,
    vault_header: &VaultHeader,
    metadata_store: &SqlCipherMetadataStore,
    manifest_key: &ManifestKey,
    sqlcipher_key: &SqlcipherKey,
) -> Result<StoredCopy, SyncError> {
    let header =
        read_folder_contents(cloud_transport, staging_dir, vault_header, metadata_store).await?;
    if header == FolderContents::AnotherVault {
        return Err(SyncError::FolderHasAnotherVault);
    }
    let manifest = read_manifest_contents(
        cloud_transport,
        staging_dir,
        header,
        vault_header,
        metadata_store,
        manifest_key,
        sqlcipher_key,
    )
    .await?;
    match (header, &manifest) {
        (FolderContents::UnknownKeys, ManifestContents::Unreadable) => {
            Err(SyncError::KeysChangedElsewhere)
        }
        // A key change sends the header before the usual manifest. If that one is missing or still has
        // the keys of this device, the change isn't finished. Files that wait on the other device can be
        // missing too, and older versions can't fetch the vault yet.
        (FolderContents::UnknownKeys, _) => Err(SyncError::KeyChangeUnfinishedElsewhere),
        (FolderContents::ReplacedKeys, ManifestContents::Unreadable)
            if !is_last_seen_manifest(cloud_transport, staging_dir, metadata_store).await? =>
        {
            Err(SyncError::OldKeysSyncedElsewhere)
        }
        (FolderContents::Empty, ManifestContents::Missing)
            if last_seen_manifest(metadata_store).await?.is_some() =>
        {
            Err(SyncError::StorageEmptied)
        }
        _ => Ok(StoredCopy { header, manifest }),
    }
}

/// Like [`check_folder_before_writing`], for a backup or a folder that the vault is moved to.
///
/// Such a folder is often an old copy, so unknown keys get another error there.
pub(crate) async fn check_backup_before_writing(
    backup_transport: &dyn CloudTransport,
    staging_dir: &Path,
    vault_header: &VaultHeader,
    metadata_store: &SqlCipherMetadataStore,
) -> Result<FolderContents, SyncError> {
    match read_folder_contents(backup_transport, staging_dir, vault_header, metadata_store).await? {
        FolderContents::AnotherVault => Err(SyncError::FolderHasAnotherVault),
        FolderContents::UnknownKeys => Err(SyncError::BackupHasUnknownKeys),
        contents => Ok(contents),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
    use crate::storage::cloud::vault_header::Argon2ParametersJson;
    use crate::storage::cloud::{VAULT_HEADER_BLOB_NAME, upload_vault_header};
    use base64::Engine as _;

    fn header_with_salt(vault_id: Uuid, salt: u8) -> VaultHeader {
        VaultHeader {
            vault_id: vault_id.to_string(),
            schema_version: VaultHeader::SCHEMA_VERSION,
            tier: 1,
            argon2_salt: base64::engine::general_purpose::STANDARD.encode([salt; 32]),
            argon2_params: Argon2ParametersJson {
                memory_cost: 65_536,
                time_cost: 3,
                parallelism: 4,
            },
            key_file_blake3: None,
            recovery_slots: Vec::new(),
            name: None,
        }
    }

    #[tokio::test]
    async fn test_read_folder_contents_tells_the_cases_apart() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("vault.db");
        let vault_id = Uuid::new_v4();
        let store =
            SqlCipherMetadataStore::create(&database, &[7u8; 32], vault_id, 4_194_304, false)
                .await
                .unwrap();
        let connection = crate::storage::sqlcipher::open_sqlcipher(
            &database,
            &crate::crypto::SqlcipherKey::from_bytes([7u8; 32]),
        )
        .unwrap();
        let first_salt = header_with_salt(vault_id, 1).argon2_salt;
        note_key_change(&connection, std::slice::from_ref(&first_salt)).unwrap();
        let second_salt = header_with_salt(vault_id, 2).argon2_salt;
        for _ in 0..2 {
            remember_replaced_salt(&store, &second_salt).await.unwrap();
        }
        assert_eq!(
            store.get_meta(REPLACED_SALTS_META_KEY).await.unwrap(),
            Some(format!("{first_salt},{second_salt}"))
        );
        let current = header_with_salt(vault_id, 3);
        let cloud = MockCloudTransport::new();
        // The folder doesn't exist before the first sync.
        let staging_dir = directory.path().join("staging");
        let read = || read_folder_contents(&cloud, &staging_dir, &current, &store);

        assert_eq!(read().await.unwrap(), FolderContents::Empty);
        for (found, expected) in [
            (header_with_salt(vault_id, 1), FolderContents::ReplacedKeys),
            (header_with_salt(vault_id, 2), FolderContents::ReplacedKeys),
            (current.clone(), FolderContents::CurrentKeys),
            (header_with_salt(vault_id, 4), FolderContents::UnknownKeys),
            (
                header_with_salt(Uuid::new_v4(), 3),
                FolderContents::AnotherVault,
            ),
        ] {
            upload_vault_header(&found, &cloud, &staging_dir)
                .await
                .unwrap();
            assert_eq!(read().await.unwrap(), expected);
        }

        cloud
            .inject_failure(VAULT_HEADER_BLOB_NAME, CloudTransportErrorKind::Timeout)
            .await;
        assert!(
            matches!(read().await, Err(SyncError::Transport { .. })),
            "a folder that can't be reached is not an empty one"
        );

        let damaged = directory.path().join("damaged.json");
        std::fs::write(&damaged, b"{").unwrap();
        cloud
            .upload_blob(&damaged, VAULT_HEADER_BLOB_NAME)
            .await
            .unwrap();
        assert_eq!(read().await.unwrap(), FolderContents::DamagedHeader);
    }
}
