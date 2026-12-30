//! The storage that the user chooses: for a new vault, for a backup, or to fetch a vault from.

use serde::Deserialize;
use thiserror::Error;
use uuid::Uuid;

use super::destination_session::{DestinationSession, DestinationType};
use super::login::Login;
use super::remote_path::compose_storage_path;
use super::storage_folder::{StorageFolder, StorageFolderError};
use super::{CloudTransport, CloudTransportError, VAULT_HEADER_BLOB_NAME};
use crate::storage::device_id::get_or_create_device_id;
use crate::storage::error::StorageError;

/// Where a vault keeps its list of files and the files themselves, in its storage.
const FOLDERS_OF_A_VAULT: [&str; 2] = ["manifest/", "vault/"];

/// What the window sends when the user has chosen a storage.
///
/// The only way to use it is [`Self::into_destination`], which refuses it if something is missing.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChosenStorage {
    /// A folder on this computer, on a drive or on a network share.
    Folder { path: String },
    /// A storage that rclone signs in to.
    Cloud {
        login: ChosenLogin,
        /// Empty if this provider has no buckets.
        bucket: String,
        /// Empty for the top folder.
        folder: String,
    },
}

/// The login for a storage, as the window has it.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum ChosenLogin {
    /// From a sign-in, or from the fields of the window.
    Settings(Login),
    /// One section of an rclone config, which the user has pasted.
    PastedSection(String),
}

/// Leaves out the login.
impl std::fmt::Debug for ChosenStorage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Folder { .. } => "Folder",
            Self::Cloud { .. } => "Cloud",
        })
    }
}

/// What the chosen storage is for.
pub(crate) enum StorageUse {
    NewVault,
    /// The storage already has the vault, so its place isn't up to the app.
    ExistingVault,
    NewBackup {
        name: String,
    },
}

/// Why the chosen storage can't be used. The texts are shown to the user.
#[derive(Debug, Error)]
pub enum ChosenStorageError {
    #[error(transparent)]
    Folder(#[from] StorageFolderError),
    #[error("Give the backup a name.")]
    NameMissing,
    #[error("Sign in to the storage first.")]
    LoginMissing,
    #[error("Choose \"Folder or drive\" for a folder on this computer or on a drive.")]
    LoginIsForAFolder,
    #[error("Paste one section of an rclone config, starting with its name in [brackets].")]
    LoginInvalid,
    #[error("Enter the name of the bucket. For SMB, that is the name of the share.")]
    BucketMissing,
    #[error(
        "Use only the letters a to z, digits, '.', '-', '_' and '/' for the bucket and the folder, \
         and no '/' at the start or end."
    )]
    CloudFolderInvalid,
    #[error(
        "There is already a vault in this folder. Choose another folder name, or recover the vault \
         that is there."
    )]
    HasAVault,
    #[error(
        "There is a vault in this folder that was never synced. Choose another folder name. If you \
         have deleted that vault, delete vault-header.json in the folder and try again."
    )]
    HasAVaultWithoutFiles,
    #[error("The app can't save files in this folder. Is the drive connected?")]
    FolderNotWritable(#[source] std::io::Error),
    #[error(
        "Somebody else already uses the bucket name '{bucket}' at {storage_name}. Choose another name."
    )]
    BucketNameTaken {
        storage_name: String,
        bucket: String,
    },
    #[error(
        "The bucket doesn't exist, and the app can't create it at {storage_name}. Create it there \
         yourself and try again. Details: {source}"
    )]
    BucketNotCreated {
        storage_name: String,
        source: CloudTransportError,
    },
    #[error("{storage_name} can't be reached")]
    Unreachable {
        storage_name: String,
        source: CloudTransportError,
    },
    #[error("the ID of this device can't be saved")]
    DeviceId(#[from] StorageError),
}

impl ChosenStorage {
    /// Checks the storage and turns it into a destination that can be saved in a vault.
    pub(crate) async fn into_destination(
        self,
        storage_use: StorageUse,
    ) -> Result<DestinationSession, ChosenStorageError> {
        let backup_name = match &storage_use {
            StorageUse::NewVault | StorageUse::ExistingVault => None,
            StorageUse::NewBackup { name } if name.trim().is_empty() => {
                return Err(ChosenStorageError::NameMissing);
            }
            StorageUse::NewBackup { name } => Some(name.clone()),
        };
        let destination_id = Uuid::new_v4().hyphenated().to_string();

        let mut destination = DestinationSession {
            destination_id,
            label: String::new(),
            destination_type: DestinationType::Cloud,
            login: Login::for_folder(),
            bucket: String::new(),
            path_prefix: String::new(),
            is_primary: backup_name.is_none(),
            device_id: None,
        };
        match self {
            Self::Folder { path } => {
                let folder = StorageFolder::parse(&path)?;
                if !matches!(storage_use, StorageUse::ExistingVault) {
                    folder.refuse_shared_place(dirs::home_dir().as_deref())?;
                }
                destination.destination_type = DestinationType::LocalPath;
                destination.path_prefix = path;
                // Other devices don't have this folder. Without the ID, no device would use it.
                destination.device_id = Some(get_or_create_device_id().await?);
            }
            Self::Cloud {
                login,
                bucket,
                folder,
            } => {
                let login = match login {
                    ChosenLogin::Settings(login) => login,
                    ChosenLogin::PastedSection(section) if section.trim().is_empty() => {
                        return Err(ChosenStorageError::LoginMissing);
                    }
                    ChosenLogin::PastedSection(section) => Login::from_section(&section)
                        .map_err(|_| ChosenStorageError::LoginInvalid)?,
                };
                if login.storage_type() == "local" {
                    return Err(ChosenStorageError::LoginIsForAFolder);
                }
                // rclone would take the first part of every path for the bucket, so listing works, but
                // the vault's header can't be saved.
                if login.has_buckets() && bucket.trim().is_empty() {
                    return Err(ChosenStorageError::BucketMissing);
                }
                compose_storage_path(&bucket, &folder)
                    .map_err(|_| ChosenStorageError::CloudFolderInvalid)?;
                destination.login = login;
                destination.bucket = bucket;
                destination.path_prefix = folder;
            }
        }
        destination.label = backup_name.unwrap_or_else(|| destination.storage_name());
        Ok(destination)
    }
}

/// Makes sure that a new vault can be saved in this storage, and creates its folder or bucket.
///
/// A place that already has a vault is refused, because the new vault would overwrite it.
pub(crate) async fn prepare_for_new_vault(
    destination: &DestinationSession,
    transport: &dyn CloudTransport,
) -> Result<(), ChosenStorageError> {
    if destination.destination_type == DestinationType::LocalPath {
        return prepare_folder(StorageFolder::parse(&destination.path_prefix)?).await;
    }

    let unreachable = |source| ChosenStorageError::Unreachable {
        storage_name: destination.label.clone(),
        source,
    };
    // The transport already points at the chosen folder, so list that folder itself.
    match transport.list_blobs("").await {
        Ok(blobs) => {
            let has_header = blobs.iter().any(|blob| blob == VAULT_HEADER_BLOB_NAME);
            let has_files = blobs.iter().any(|blob| {
                FOLDERS_OF_A_VAULT
                    .iter()
                    .any(|folder| blob.starts_with(folder))
            });
            return refuse_vault_in_storage(has_header, has_files);
        }
        Err(CloudTransportError::NotFound) => {}
        Err(error) => return Err(unreachable(error)),
    }

    match transport.ensure_container().await {
        Ok(()) => {}
        Err(CloudTransportError::BucketNameTaken) => {
            return Err(ChosenStorageError::BucketNameTaken {
                storage_name: destination.label.clone(),
                bucket: destination.bucket.clone(),
            });
        }
        Err(source) => {
            return Err(ChosenStorageError::BucketNotCreated {
                storage_name: destination.label.clone(),
                source,
            });
        }
    }

    // NotFound is acceptable: Drive creates the folder at the first upload.
    match transport.list_blobs("").await {
        Ok(_) | Err(CloudTransportError::NotFound) => Ok(()),
        Err(error) => Err(unreachable(error)),
    }
}

/// A header without files is from a vault that was never synced, and may be deleted by now. The advice
/// to recover it would lead nowhere.
fn refuse_vault_in_storage(has_header: bool, has_files: bool) -> Result<(), ChosenStorageError> {
    match (has_header, has_files) {
        (true, true) => Err(ChosenStorageError::HasAVault),
        (true, false) => Err(ChosenStorageError::HasAVaultWithoutFiles),
        (false, _) => Ok(()),
    }
}

/// Creates the folder if it isn't there, and saves a file in it to see if that works.
async fn prepare_folder(folder: StorageFolder) -> Result<(), ChosenStorageError> {
    let path = folder.path().to_path_buf();
    let prepared = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&path)?;
        let has_header = path.join(VAULT_HEADER_BLOB_NAME).try_exists()?;
        let has_files = FOLDERS_OF_A_VAULT
            .iter()
            .any(|folder| path.join(folder).exists());
        if !has_header {
            tempfile::NamedTempFile::new_in(&path)?.close()?;
        }
        Ok((has_header, has_files))
    })
    .await
    .unwrap_or_else(|error| Err(std::io::Error::other(error)));
    let (has_header, has_files) = prepared.map_err(ChosenStorageError::FolderNotWritable)?;
    refuse_vault_in_storage(has_header, has_files)
}
