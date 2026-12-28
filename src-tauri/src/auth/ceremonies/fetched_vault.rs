//! Puts a vault from its storage on this computer, without losing what is already there.
//!
//! The vault's folder can still have a database, although the app doesn't show the vault, because the
//! header next to it is missing or damaged. That database can have files that are nowhere else. So:
//!
//! 1. [`find_fitting_header`] tries if the database opens with the header from the storage. Then the header
//!    is all that was missing.
//! 2. Otherwise [`FetchedVault`] makes the vault in a folder of its own. Nothing in the vault's folder
//!    changes until that is complete, so a wrong password or a lost connection does no harm.
//! 3. Then the old folder goes to the [`replaced_vaults`] as it is, and the new one takes its place. Nothing
//!    in the old one is deleted or mixed with the new one.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::helpers::VaultChangeFailure;
use super::types::CopyOnThisComputer;
use crate::auth::TransportProvider;
use crate::auth::error::AuthenticationError;
use crate::auth::local_header::{self, OtherHeader};
use crate::auth::replaced_vaults;
use crate::auth::session::SessionKeys;
use crate::crypto::{SqlcipherKey, VaultId};
use crate::platform::files_in_use::{is_in_use, rename_when_closed};
use crate::storage::cloud::folder_check::note_fetched_copy;
use crate::storage::cloud::key_upload::download_manifest_for_header;
use crate::storage::cloud::sync::verify_blob_checksum;
use crate::storage::cloud::vault_header::VaultHeader;
use crate::storage::cloud::{CloudTransportError, ManifestBackupSyncError};
use crate::storage::error::StorageError;
use crate::storage::{SqlCipherMetadataStore, staging};

/// Folder next to the vaults where a vault is until it is complete. The app only looks for vaults one level
/// higher.
const FETCHING_DIRECTORY_NAME: &str = "fetching";

/// How long to wait before the blobs that couldn't be read are tried once more.
const SECOND_TRY_DELAY: Duration = Duration::from_secs(3);

/// Returns the folder where a vault is until its fetch is complete.
pub(crate) fn fetching_directory(vault_directory: &Path, vault_id: &str) -> PathBuf {
    vault_directory
        .with_file_name(FETCHING_DIRECTORY_NAME)
        .join(vault_id)
}

/// Fails if the app already shows the vault on this computer.
pub(super) async fn refuse_vault_on_this_computer(
    vault_db_path: &Path,
    vault_id: &VaultId,
) -> Result<(), AuthenticationError> {
    let header_path = local_header::header_path_for(vault_db_path)?;
    if exists(vault_db_path).await?
        && local_header::has_header(&header_path, &vault_id.to_uuid().to_string()).await?
    {
        return Err(AuthenticationError::VaultAlreadyOnThisComputer);
    }
    Ok(())
}

/// Which header gives the keys of the vault's database, and what it opens.
pub(super) enum FittingHeader<Opened> {
    /// The one that was asked about.
    Given(Opened),
    /// One that an interrupted key change has left behind.
    Other(OtherHeader, Opened),
    /// None, or there is no database. This is what the given one opens.
    None(Result<Opened, AuthenticationError>),
}

/// Finds the header that gives the keys of the vault's database.
///
/// `open` gets the keys from a header, with what the user typed.
///
/// # Errors
/// If it can't be told, for example because another program uses the database or a header. That is never
/// taken for a "no": the database would then be put aside, although it is fine.
pub(super) async fn find_fitting_header<Opened: AsRef<SessionKeys>>(
    vault_db_path: &Path,
    given: &VaultHeader,
    open: impl Fn(&VaultHeader) -> Result<Opened, AuthenticationError>,
) -> Result<FittingHeader<Opened>, AuthenticationError> {
    let given_opened = open(given);
    if !exists(vault_db_path).await? {
        return Ok(FittingHeader::None(given_opened));
    }
    if let Ok(opened) = &given_opened
        && vault_opens_with(vault_db_path, opened.as_ref()).await?
    {
        return given_opened.map(FittingHeader::Given);
    }
    let header_path = local_header::header_path_for(vault_db_path)?;
    let others = local_header::find_other_headers(&header_path, given).await;
    for other in others.found {
        match open(&other.header) {
            Ok(opened) if vault_opens_with(vault_db_path, opened.as_ref()).await? => {
                return Ok(FittingHeader::Other(other, opened));
            }
            Err(error @ AuthenticationError::MemoryLockFailed(_)) => return Err(error),
            // Another password or phrase, or a damaged header.
            Ok(_) | Err(_) => {}
        }
    }
    if let Some(error) = others.unreadable {
        return Err(error);
    }
    Ok(FittingHeader::None(given_opened))
}

/// Returns whether the app can open the vault with these keys.
///
/// The key alone isn't enough: a damaged database with a header next to it could be neither opened nor
/// fetched again.
async fn vault_opens_with(
    vault_db_path: &Path,
    keys: &SessionKeys,
) -> Result<bool, AuthenticationError> {
    let open = || SqlCipherMetadataStore::open(vault_db_path, keys.sqlcipher_key.expose());
    let mut opened = open().await;
    if !matches!(opened, Ok(_) | Err(StorageError::Io(_))) {
        // SQLite also says "damaged" about a page that it can't read. So only believe it when the whole
        // file can be read.
        read_to_the_end(vault_db_path).await.map_err(file_error)?;
        opened = open().await;
    }
    match opened {
        Ok(_) => Ok(true),
        Err(StorageError::Io(error)) => {
            tracing::error!(?error, "Can't tell if the vault on this computer opens");
            Err(AuthenticationError::VaultFilesInUse)
        }
        Err(error) => {
            tracing::info!(
                ?error,
                "The vault on this computer doesn't open with these keys"
            );
            Ok(false)
        }
    }
}

async fn read_to_the_end(path: &Path) -> std::io::Result<()> {
    let mut file = tokio::fs::File::open(path).await?;
    tokio::io::copy(&mut file, &mut tokio::io::sink()).await?;
    Ok(())
}

/// A vault that was downloaded, and isn't in the place yet where the app looks for it.
///
/// It is removed when the value is dropped before [`FetchedVault::put_in_place`].
pub(super) struct FetchedVault {
    directory: PathBuf,
    vault_db_path: PathBuf,
    /// The folder where the app looks for the vault.
    vault_directory: PathBuf,
    vault_id: String,
    /// The names and checksums of all blobs on the list of files that was downloaded.
    blob_checksums: HashMap<String, [u8; 32]>,
}

impl Drop for FetchedVault {
    fn drop(&mut self) {
        if let Err(error) = remove_directory(&self.directory) {
            tracing::warn!(?error, "Failed to remove the folder of a fetched vault");
        }
    }
}

impl FetchedVault {
    /// Downloads the vault that goes to `destination_db_path`, and saves `header` next to it.
    pub(super) async fn download(
        cloud_transport: &dyn TransportProvider,
        header: &VaultHeader,
        vault_id: &VaultId,
        keys: &SessionKeys,
        destination_db_path: &Path,
    ) -> Result<Self, AuthenticationError> {
        let (Some(vault_directory), Some(database_name)) = (
            destination_db_path.parent(),
            destination_db_path.file_name(),
        ) else {
            return Err(AuthenticationError::VaultHeaderInvalid);
        };
        let vault_id_text = vault_id.to_uuid().to_string();
        let directory = fetching_directory(vault_directory, &vault_id_text);
        // From a fetch that was stopped.
        remove_directory(&directory).map_err(file_error)?;
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(file_error)?;
        let mut vault = Self {
            vault_db_path: directory.join(database_name),
            directory,
            vault_directory: vault_directory.to_path_buf(),
            vault_id: vault_id_text,
            blob_checksums: HashMap::new(),
        };

        let staging_dir = staging::default_staging_directory()
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
        staging::ensure_staging_directory(&staging_dir)
            .await
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
        let manifest = download_manifest_for_header(
            cloud_transport,
            &staging_dir,
            keys.manifest_key.expose(),
            vault_id,
            &header.argon2_salt,
            &vault.vault_db_path,
            &SqlcipherKey::from_slice(keys.sqlcipher_key.expose()),
        )
        .await
        .map_err(map_manifest_backup_sync_error)?;
        let store = SqlCipherMetadataStore::open(&vault.vault_db_path, keys.sqlcipher_key.expose())
            .await
            .map_err(database_error)?;
        note_fetched_copy(&store, &manifest).await;
        vault.blob_checksums = store
            .list_sync_chunks()
            .await
            .map_err(database_error)?
            .into_iter()
            .map(|blob| (blob.blob_name, blob.blake3_checksum))
            .collect();
        drop(store);

        let header_path = local_header::header_path_for(&vault.vault_db_path)?;
        local_header::replace_header(&header_path, header).await?;
        Ok(vault)
    }

    /// Returns where the database is until the vault is put in place.
    pub(super) fn vault_db_path(&self) -> &Path {
        &self.vault_db_path
    }

    /// Moves the vault to where the app looks for it, and calls `open` there. A copy that is in the way is
    /// kept.
    ///
    /// Nothing is moved back after an error. The app can also be stopped between any two steps, so the next
    /// fetch must be able to go on from there anyway.
    ///
    /// # Errors
    /// - [`AuthenticationError::VaultFilesInUse`] — nothing was changed.
    /// - [`AuthenticationError::OldCopyPutAside`] — only the old copy has moved.
    /// - Others come from `open`, see [`after_recovery`]. The new vault is in its place then.
    pub(super) async fn put_in_place(
        self,
        open: impl Future<Output = Result<(), AuthenticationError>>,
    ) -> Result<CopyOnThisComputer, VaultChangeFailure> {
        if !self.add_waiting_blobs().await.map_err(file_error)? {
            // A read error can be over in a moment. One that lasts may not stop every fetch.
            tokio::time::sleep(SECOND_TRY_DELAY).await;
            self.add_waiting_blobs().await.map_err(file_error)?;
        }
        // An earlier fetch can have been stopped after it had put the old copy aside.
        let had_copies = replaced_vaults::has_copies_of(&self.vault_directory, &self.vault_id)
            .await
            .map_err(file_error)?;
        let is_kept = replaced_vaults::keep(&self.vault_directory, &self.vault_id)
            .await
            .map_err(file_error)?;
        let has_copies = had_copies || is_kept;
        if let Err(error) = rename_when_closed(&self.directory, &self.vault_directory).await {
            let error = file_error(error);
            return Err(if has_copies {
                AuthenticationError::OldCopyPutAside.into()
            } else {
                error.into()
            });
        }
        open.await.map_err(|error| VaultChangeFailure {
            error: after_recovery(error),
            nothing_changed: false,
        })?;
        Ok(if has_copies {
            CopyOnThisComputer::Kept
        } else {
            CopyOnThisComputer::None
        })
    }

    /// Adds the blobs that wait for upload on this computer, if the list of files has them.
    ///
    /// A key change sends a list with files that aren't uploaded yet. Their blobs are then only here. The next
    /// sync sends what is added, so a damaged blob stays behind: a good one can be in the storage.
    ///
    /// Returns whether all of them could be read. The others also stay behind.
    async fn add_waiting_blobs(&self) -> std::io::Result<bool> {
        let mut could_read_all = true;
        let pending = self.directory.join("staging").join("pending");
        tokio::fs::create_dir_all(&pending).await?;
        let mut copies = replaced_vaults::copies_of(&self.vault_directory, &self.vault_id).await?;
        copies.push(self.vault_directory.clone());
        for copy in copies {
            let mut waiting = match tokio::fs::read_dir(copy.join("staging").join("pending")).await
            {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                result => result?,
            };
            while let Some(blob) = waiting.next_entry().await? {
                let file_name = blob.file_name();
                let Some(checksum) = file_name
                    .to_str()
                    .and_then(|name| name.strip_suffix(".blob"))
                    .and_then(|blob_name| self.blob_checksums.get(blob_name))
                else {
                    continue;
                };
                let target = pending.join(&file_name);
                if tokio::fs::try_exists(&target).await? {
                    continue;
                }
                match verify_blob_checksum(&blob.path(), checksum).await {
                    Ok(true) => {}
                    Ok(false) => {
                        tracing::warn!(?file_name, "A damaged blob stays in the replaced copy");
                        continue;
                    }
                    Err(error) if is_in_use(&error) => return Err(error),
                    Err(error) => {
                        tracing::warn!(?file_name, ?error, "Failed to read a blob that waits");
                        could_read_all = false;
                        continue;
                    }
                }
                // Blobs are never changed, so a second name for the same file is enough. Some drives can't
                // give one.
                if tokio::fs::hard_link(blob.path(), &target).await.is_err() {
                    tokio::fs::copy(blob.path(), &target).await?;
                }
            }
        }
        Ok(could_read_all)
    }
}

/// Explains that a recovery has already changed the vault on this computer, if it can't be opened now.
pub(super) fn after_recovery(error: AuthenticationError) -> AuthenticationError {
    match error {
        AuthenticationError::VaultFilesInUse => AuthenticationError::RecoveredVaultInUse,
        error => error,
    }
}

/// Returns whether there is a file or folder at `path`.
pub(super) async fn exists(path: &Path) -> Result<bool, AuthenticationError> {
    tokio::fs::try_exists(path).await.map_err(file_error)
}

fn remove_directory(directory: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(directory) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn file_error(error: std::io::Error) -> AuthenticationError {
    tracing::error!(?error, "Failed to read or change the folder of a vault");
    AuthenticationError::VaultFilesInUse
}

/// Maps an error from the database that was just downloaded.
fn database_error(error: StorageError) -> AuthenticationError {
    tracing::error!(
        ?error,
        "Failed to open the list of files that was downloaded"
    );
    match error {
        StorageError::Io(_) => AuthenticationError::VaultFilesInUse,
        _ => AuthenticationError::InvalidCredentials,
    }
}

/// Maps manifest-backup sync failures into ceremony-visible auth errors.
fn map_manifest_backup_sync_error(error: ManifestBackupSyncError) -> AuthenticationError {
    match error {
        ManifestBackupSyncError::CryptoFailed | ManifestBackupSyncError::IntegrityCheckFailed => {
            AuthenticationError::InvalidCredentials
        }
        ManifestBackupSyncError::Transport(CloudTransportError::NotFound)
        | ManifestBackupSyncError::Vacuum(_)
        | ManifestBackupSyncError::ExportRead(_) => AuthenticationError::VaultHeaderInvalid,
        ManifestBackupSyncError::StagingIo(_) | ManifestBackupSyncError::DbPersistIo(_) => {
            AuthenticationError::VaultFilesInUse
        }
        ManifestBackupSyncError::Transport(_) => AuthenticationError::StorageUnreachable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Tier;
    use crate::auth::ceremonies::helpers::{
        argon2_parameters_from_json, decode_base64_32, encode_base64,
    };
    use crate::auth::ceremonies::test_support::*;

    /// A vault with a damaged database, its keys, and what was downloaded to replace it.
    async fn fetch_for_damaged_vault() -> (VaultOnDisk, SessionKeys, FetchedVault) {
        let vault = create_vault_on_disk(Tier::One).await;
        vault.sync_with(&vault.cloud).await.unwrap();
        vault.session.lock().await;
        let header = vault.saved_header();
        let keys = SessionKeys::derive(
            TEST_PASSWORD,
            None,
            &decode_base64_32(&header.argon2_salt).unwrap(),
            &argon2_parameters_from_json(&header.argon2_params),
        )
        .unwrap();
        std::fs::write(&vault.vault_db_path, DAMAGED).unwrap();
        let fetched = FetchedVault::download(
            &vault.cloud,
            &header,
            &vault.vault_id,
            &keys,
            &vault.vault_db_path,
        )
        .await
        .unwrap();
        (vault, keys, fetched)
    }

    const DAMAGED: &[u8] = b"a damaged database";

    /// Nothing is moved back: the user must hear that the vault is there, and keep a new key file.
    async fn assert_new_vault_stays(vault: &VaultOnDisk, failure: VaultChangeFailure) {
        assert!(!failure.nothing_changed);
        assert_eq!(failure.error.kind_name(), "RecoveredVaultInUse");
        assert_ne!(std::fs::read(&vault.vault_db_path).unwrap(), DAMAGED);
        let vault_id = vault.vault_id.to_uuid().to_string();
        let copies = replaced_vaults::copies_of(&vault.directory, &vault_id).await;
        let old_database = copies.unwrap()[0].join("vault.db");
        assert_eq!(std::fs::read(old_database).unwrap(), DAMAGED);
    }

    #[tokio::test]
    async fn test_put_in_place_when_the_vault_does_not_open_leaves_it_there() {
        let _lock = ceremony_lock().await;
        let (vault, keys, fetched) = fetch_for_damaged_vault().await;

        let result = fetched
            .put_in_place(async { Err(AuthenticationError::VaultFilesInUse) })
            .await;

        let failure = result.expect_err("the vault didn't open");
        assert_new_vault_stays(&vault, failure).await;
        assert!(vault_opens_with(&vault.vault_db_path, &keys).await.unwrap());
    }

    /// A virus scanner can lock the new database right after the switch. That isn't a wrong password.
    #[cfg(windows)]
    #[tokio::test]
    async fn test_put_in_place_while_a_scanner_locks_the_new_database_leaves_it_there() {
        const NOTHING: u32 = 0;
        let _lock = ceremony_lock().await;
        let (vault, keys, fetched) = fetch_for_damaged_vault().await;
        let session = test_session_manager();
        let reservation = session.reserve_session_install().await.unwrap();
        let vault_id = vault.vault_id.to_uuid().to_string();

        let result = fetched
            .put_in_place(async {
                let _scanner = hold_open(&vault.vault_db_path, NOTHING);
                session
                    .finalize_session_install(reservation, keys, vault_id, &vault.vault_db_path)
                    .await
            })
            .await;

        let failure = result.expect_err("the vault didn't open");
        assert_new_vault_stays(&vault, failure).await;
    }

    /// The old copy has moved already, so "nothing was changed" would be wrong. Without one it is right.
    #[cfg(windows)]
    #[tokio::test]
    async fn test_put_in_place_that_can_not_move_the_new_vault_tells_where_the_old_copy_is() {
        const READ: u32 = 1;
        let _lock = ceremony_lock().await;
        for (has_old_copy, expected) in [(true, "OldCopyPutAside"), (false, "VaultFilesInUse")] {
            let (vault, _keys, fetched) = fetch_for_damaged_vault().await;
            if !has_old_copy {
                std::fs::remove_dir_all(&vault.directory).unwrap();
            }
            let fetching = fetched.directory.clone();
            let scanner = hold_open(fetched.vault_db_path(), READ);

            let result = fetched.put_in_place(async { Ok(()) }).await;

            drop(scanner);
            std::fs::remove_dir_all(fetching).unwrap();
            let failure = result.expect_err("the vault can't be moved");
            assert!(failure.nothing_changed, "nothing has the new keys");
            assert_eq!(failure.error.kind_name(), expected);
            assert!(!vault.directory.exists());
            let vault_id = vault.vault_id.to_uuid().to_string();
            let copies = replaced_vaults::copies_of(&vault.directory, &vault_id).await;
            assert_eq!(copies.unwrap().len(), usize::from(has_old_copy));
        }
    }

    /// SQLite calls a page that it can't read damaged. The database is fine, so it may not be put aside.
    #[cfg(windows)]
    #[tokio::test]
    async fn test_vault_opens_with_a_page_that_can_not_be_read_does_not_guess() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::LockFile;
        const PAGE_SIZE: u32 = 4096;
        let _lock = ceremony_lock().await;
        let vault = create_vault_on_disk(Tier::One).await;
        vault.session.lock().await;
        let header = vault.saved_header();
        let keys = SessionKeys::derive(
            TEST_PASSWORD,
            None,
            &decode_base64_32(&header.argon2_salt).unwrap(),
            &argon2_parameters_from_json(&header.argon2_params),
        )
        .unwrap();
        let database = std::fs::File::open(&vault.vault_db_path).unwrap();
        let handle = HANDLE(database.as_raw_handle());
        // The first page is fine, so the key fits.
        // SAFETY: the handle belongs to `database`, which is open until after the check.
        unsafe { LockFile(handle, PAGE_SIZE, 0, PAGE_SIZE, 0) }.unwrap();

        let result = vault_opens_with(&vault.vault_db_path, &keys).await;

        drop(database);
        assert!(
            matches!(result, Err(AuthenticationError::VaultFilesInUse)),
            "{result:?}"
        );
        assert!(matches!(
            vault_opens_with(&vault.vault_db_path, &keys).await,
            Ok(true)
        ));
    }

    /// When the keys of a header can't be made, nothing shows that they don't fit.
    #[tokio::test]
    async fn test_find_fitting_header_without_memory_for_the_keys_does_not_guess() {
        let _lock = ceremony_lock().await;
        let vault = create_vault_on_disk(Tier::One).await;
        vault.session.lock().await;
        let mut given = vault.saved_header();
        given.argon2_salt = encode_base64(&[7; 32]);
        local_header::save_next_header(&vault.header_path, &vault.saved_header())
            .await
            .unwrap();

        let result = find_fitting_header(&vault.vault_db_path, &given, |header| {
            if header.argon2_salt == given.argon2_salt {
                SessionKeys::from_master_key_bytes(&zeroize::Zeroizing::new([7; 32]))
            } else {
                Err(AuthenticationError::MemoryLockFailed(
                    "no memory".to_owned(),
                ))
            }
        })
        .await;

        assert!(matches!(
            result,
            Err(AuthenticationError::MemoryLockFailed(_))
        ));
    }
}
