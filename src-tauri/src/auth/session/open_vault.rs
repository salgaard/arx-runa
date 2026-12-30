//! The open vault: everything that is only there while a vault is open.
//!
//! See Decision-014. Nothing else in the app keeps a part of it. Work borrows it through a
//! [`VaultHandle`](super::VaultHandle), and a lock waits until nothing of it is in use any more.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use tokio::sync::watch;

use super::activity::Activity;
use super::keys::SessionKeys;
use crate::auth::error::AuthenticationError;
use crate::auth::local_header::header_path_for;
use crate::auth::staging::staging_directory;
use crate::memory::{InUse, Marker};
use crate::storage::cloud::confirmed_upload::discard_lists_of_stopped_work;
use crate::storage::cloud::connection::{Connector, OpenConnections};
use crate::storage::cloud::destination_session::{DestinationSession, get_primary_destination};
use crate::storage::cloud::login::remove_old_login_files;
use crate::storage::cloud::no_storage::NoStorage;
use crate::storage::cloud::pull::discard_pulled_database;
use crate::storage::cloud::vault_header::VaultHeader;
use crate::storage::{
    CloudTransport, CloudTransportError, RcloneTransport, SqlCipherMetadataStore,
    prepare_vault_storage,
};

/// What the header says about a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultDescription {
    pub(crate) id: String,
    pub(crate) unlock_methods: UnlockMethods,
}

/// What opens a vault, apart from its password.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockMethods {
    /// The vault needs a key file together with the password.
    pub key_file: bool,
    /// The vault has a recovery phrase, which opens it without the password and the key file.
    pub recovery_phrase: bool,
}

impl From<&VaultHeader> for VaultDescription {
    fn from(header: &VaultHeader) -> Self {
        Self {
            id: header.vault_id.clone(),
            unlock_methods: UnlockMethods {
                key_file: header.tier == 2,
                recovery_phrase: !header.recovery_slots.is_empty(),
            },
        }
    }
}

/// The vault that is open, with everything that belongs to it.
pub(crate) struct OpenVault {
    id: String,
    database_path: PathBuf,
    /// The encrypted parts that wait for upload or were downloaded, and what a sync works with.
    staging_directory: PathBuf,
    unlock_methods: Mutex<UnlockMethods>,
    keys: Mutex<Arc<SessionKeys>>,
    /// `None` if there is no database, and while a pull replaces it.
    store: Mutex<Option<Arc<SqlCipherMetadataStore>>>,
    connector: Connector,
    /// The storage that the vault syncs with. A connection closes itself at a lock.
    storage: Mutex<Arc<dyn CloudTransport>>,
    last_synced_at: Mutex<Option<String>>,
    /// The files that may be shown in the file manager, because the user has saved or shared them.
    files_to_show: Mutex<HashSet<PathBuf>>,
    /// Held by whoever syncs, or needs that nobody does.
    pub(super) syncing: Arc<tokio::sync::Mutex<()>>,
    /// Held during each [`VaultHandle::finish`](super::VaultHandle::finish).
    pub(super) finishing: tokio::sync::Mutex<()>,
    /// Small files are only packed by one at a time, so that none ends up in two blobs.
    pub(super) packing: tokio::sync::Mutex<()>,
    pub(super) activity: Arc<Activity>,
    /// `true` once a lock has begun.
    pub(super) is_locking: watch::Sender<bool>,
    in_use: InUse,
    /// The last field, so that everything above is gone when a lock goes on.
    _marker: Marker,
}

/// What a lock still needs of a vault that it has let go of.
pub(super) struct Remains {
    pub(super) connections: OpenConnections,
    pub(super) in_use: InUse,
    /// Encrypted parts that were downloaded to open a file.
    pub(super) downloads: PathBuf,
}

impl OpenVault {
    /// Puts the parts of a vault together, and makes it ready for use. A storage that can't be connected doesn't
    /// stop that.
    ///
    /// Nobody may work with the vault yet: what stopped work has left is removed.
    pub(super) async fn new(
        description: VaultDescription,
        database_path: PathBuf,
        keys: SessionKeys,
        store: Option<SqlCipherMetadataStore>,
        connector: Connector,
        activity: Arc<Activity>,
    ) -> Self {
        let in_use = InUse::default();
        keys.hold_back_lock(&in_use);
        if let Some(store) = &store {
            store.hold_back_lock(in_use.marker());
        }
        let folder = database_path.parent().unwrap_or(Path::new(""));
        let vault = Self {
            id: description.id,
            staging_directory: folder.join("staging"),
            database_path,
            unlock_methods: Mutex::new(description.unlock_methods),
            keys: Mutex::new(Arc::new(keys)),
            store: Mutex::new(store.map(Arc::new)),
            connector,
            storage: Mutex::new(Arc::new(NoStorage)),
            last_synced_at: Mutex::default(),
            files_to_show: Mutex::default(),
            syncing: Arc::default(),
            finishing: tokio::sync::Mutex::default(),
            packing: tokio::sync::Mutex::default(),
            activity,
            is_locking: watch::Sender::new(false),
            _marker: in_use.marker(),
            in_use,
        };
        if let Ok(store) = vault.store() {
            vault.prepare_folder(&store).await;
            vault.connect_primary_storage().await;
        }
        vault
    }

    /// A failure is only logged, because the vault works without it.
    async fn prepare_folder(&self, store: &SqlCipherMetadataStore) {
        let staging = &self.staging_directory;
        // From before a crash. A lock removes them itself. The next step makes the folder again.
        remove_downloads(&self.downloads()).await;
        if let Err(error) = prepare_vault_storage(store, staging).await {
            tracing::warn!(?error, "Failed to prepare the storage of the vault");
        }
        // Work that was stopped has left lists with the names of all files, and a later key change doesn't reach
        // them.
        discard_pulled_database(staging).await;
        discard_lists_of_stopped_work(staging).await;
        remove_old_login_files(staging).await;
        // A key change sends its list from there.
        if let Ok(staging_of_key_changes) = staging_directory().await {
            discard_lists_of_stopped_work(&staging_of_key_changes).await;
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn database_path(&self) -> &Path {
        &self.database_path
    }

    /// The header that is saved on this computer.
    ///
    /// # Errors
    /// If the vault has no folder.
    pub(crate) fn header_path(&self) -> Result<PathBuf, AuthenticationError> {
        header_path_for(&self.database_path)
    }

    pub(crate) fn staging_directory(&self) -> &Path {
        &self.staging_directory
    }

    /// The encrypted parts that wait for upload.
    pub(super) fn pending_directory(&self) -> PathBuf {
        self.staging_directory.join("pending")
    }

    fn downloads(&self) -> PathBuf {
        self.staging_directory.join("cache")
    }

    pub(crate) fn unlock_methods(&self) -> UnlockMethods {
        *lock(&self.unlock_methods)
    }

    /// Remembers a header that has changed without new keys. With new keys, use [`Self::replace_keys`].
    pub(crate) fn update_description(&self, description: VaultDescription) {
        *lock(&self.unlock_methods) = description.unlock_methods;
    }

    /// The keys as they are now. Whoever still has them after [`Self::replace_keys`] has the old ones.
    pub(crate) fn keys(&self) -> Arc<SessionKeys> {
        Arc::clone(&lock(&self.keys))
    }

    /// Lets a lock wait for keys that the vault doesn't have yet, or that are derived again to check a password. So
    /// work on another thread can't go on with them after the lock.
    pub(crate) fn hold_back_lock_for(&self, keys: &SessionKeys) {
        keys.hold_back_lock(&self.in_use);
    }

    /// The vault's database.
    ///
    /// # Errors
    /// [`AuthenticationError::SessionNotActive`] if there is none.
    pub(crate) fn store(&self) -> Result<Arc<SqlCipherMetadataStore>, AuthenticationError> {
        let store = lock(&self.store).clone();
        store.ok_or(AuthenticationError::SessionNotActive)
    }

    /// Lets go of the database, so that its file can be replaced.
    pub(crate) fn close_store(&self) {
        *lock(&self.store) = None;
    }

    pub(crate) fn replace_store(&self, store: SqlCipherMetadataStore) {
        store.hold_back_lock(self.in_use.marker());
        *lock(&self.store) = Some(Arc::new(store));
    }

    /// Takes over the keys that the vault has got on the disk, and opens the database with them.
    ///
    /// # Errors
    /// [`AuthenticationError::InvalidCredentials`] if they don't fit. Then nothing has changed here.
    pub(crate) async fn replace_keys(
        &self,
        keys: SessionKeys,
        description: VaultDescription,
    ) -> Result<(), AuthenticationError> {
        if !keys.are_initialized() {
            tracing::error!("the new keys of the vault are empty");
            return Err(AuthenticationError::InvalidCredentials);
        }
        if self.database_path.exists() {
            let store = SqlCipherMetadataStore::open(&self.database_path, &keys.sqlcipher_key);
            let store = store.await.map_err(|error| {
                tracing::error!(?error, "the vault's database doesn't open with its new key");
                AuthenticationError::InvalidCredentials
            })?;
            self.replace_store(store);
        }
        keys.hold_back_lock(&self.in_use);
        *lock(&self.keys) = Arc::new(keys);
        self.update_description(description);
        Ok(())
    }

    /// Makes connections that the lock closes.
    pub(crate) fn connector(&self) -> &Connector {
        &self.connector
    }

    /// The storage that the vault syncs with. Without one, `is_configured()` is `false`.
    pub(crate) fn storage(&self) -> Arc<dyn CloudTransport> {
        Arc::clone(&lock(&self.storage))
    }

    #[cfg(test)]
    pub(crate) fn use_storage(&self, storage: Arc<dyn CloudTransport>) {
        *lock(&self.storage) = storage;
    }

    /// Connects the storage that the database names. If that fails, the vault has none until the next try.
    pub(crate) async fn connect_primary_storage(&self) {
        let connected = async {
            let store = self.store().map_err(|error| error.to_string())?;
            let primary = get_primary_destination(&store).await;
            let primary = primary.map_err(|error| error.to_string())?;
            let connected = self.connect_storage(primary.as_ref()).await;
            connected.map_err(|error| error.to_string())
        };
        if let Err(error) = connected.await {
            tracing::warn!(error, "Failed to connect the primary destination");
        }
    }

    /// Makes `primary` the storage that the vault syncs with. rclone only starts when it is needed.
    ///
    /// # Errors
    /// If the destination can't be used. No sync goes to the old one any more then either.
    pub(crate) async fn connect_storage(
        &self,
        primary: Option<&DestinationSession>,
    ) -> Result<(), CloudTransportError> {
        *lock(&self.storage) = Arc::new(NoStorage);
        let Some(primary) = primary else {
            return Ok(());
        };
        // Needed to share files from Google Drive.
        let service_account = match self.store() {
            Ok(store) => store.get_gdrive_sharing_config().await.ok().flatten(),
            Err(_) => None,
        };
        let service_account = service_account.and_then(|json| serde_json::from_str(&json).ok());
        let connection = RcloneTransport::new(self.connector.rclone_binary_path.clone(), primary)?
            .with_sharing_config(service_account);
        match self.connector.connections.add(connection) {
            Ok(connection) => *lock(&self.storage) = connection,
            // A lock has begun. The choice is saved already, and the next opening connects it.
            Err(CloudTransportError::ConnectionClosed) => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// When the last sync has ended, as the window shows it.
    pub(crate) fn last_synced_at(&self) -> Option<String> {
        lock(&self.last_synced_at).clone()
    }

    pub(crate) fn note_sync(&self, ended_at: String) {
        *lock(&self.last_synced_at) = Some(ended_at);
    }

    /// Lets the user show a file in the file manager until the vault is locked.
    pub(crate) fn allow_to_show(&self, file: PathBuf) {
        lock(&self.files_to_show).insert(file);
    }

    pub(crate) fn may_show(&self, file: &Path) -> bool {
        lock(&self.files_to_show).contains(file)
    }

    /// Whether a lock has begun. Work in `finish` that has many steps can stop between two of them.
    pub(crate) fn is_locking(&self) -> bool {
        *self.is_locking.borrow()
    }

    /// Says that something still happens, so that the vault doesn't lock itself.
    pub(crate) fn note_activity(&self) {
        self.activity.note();
    }

    pub(super) fn remains(&self) -> Remains {
        Remains {
            connections: self.connector.connections.clone(),
            in_use: self.in_use.clone(),
            downloads: self.downloads(),
        }
    }
}

/// Removes the encrypted parts that were downloaded to open files.
pub(super) async fn remove_downloads(downloads: &Path) {
    match tokio::fs::remove_dir_all(downloads).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!(?error, "Failed to remove the downloaded parts of files");
        }
        _ => {}
    }
}

/// Nothing here can panic while it holds a lock.
fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
