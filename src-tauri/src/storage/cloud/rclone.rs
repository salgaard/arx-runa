//! The cloud transport that uses the bundled rclone.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;

use super::b2_versions::{self, B2Folder, delete_all_versions};
use super::backup::BLOB_FOLDER;
use super::connection::Connection;
use super::destination_session::DestinationSession;
use super::key_upload::{MANIFEST_FOLDER, is_next_manifest};
use super::login::Login;
use super::manifest_backup::MANIFEST_BACKUP_BLOB_NAME;
use super::remote_path::{compose_storage_path, validate_remote_path, validate_remote_prefix};
use super::running_rclone::{RunningRclone, in_storage, in_storage_with, on_this_computer};
use super::share_login::b2_key;
use super::storage_folder::StorageFolder;
use super::vault_header_io::VAULT_HEADER_BLOB_NAME;
use super::{CloudTransport, CloudTransportError, DestinationType};
use crate::platform::files_in_use::rename_when_closed;
use crate::storage::validation::validate_blob_name_uuid_v4;

/// The settings that decide if a deleted file goes to the trash: rclone's type of the storage, the one that moves
/// it there, and the one that deletes it for good.
///
/// Also given where they are the default, because a login that the user has pasted can say something else. The
/// other types have no such setting. Most have no trash that rclone can use.
///
/// B2 can't delete for good with rclone, see [`delete_all_versions`].
const TRASH_SETTINGS: [(&str, &str, Option<&str>); 10] = [
    ("b2", "hard_delete=false", None),
    ("drime", "hard_delete=false", Some("hard_delete=true")),
    ("drive", "use_trash=true", Some("use_trash=false")),
    ("jottacloud", "hard_delete=false", Some("hard_delete=true")),
    ("mega", "hard_delete=false", Some("hard_delete=true")),
    ("onedrive", "hard_delete=false", Some("hard_delete=true")),
    ("pikpak", "use_trash=true", Some("use_trash=false")),
    ("quatrix", "hard_delete=false", Some("hard_delete=true")),
    ("sugarsync", "hard_delete=false", Some("hard_delete=true")),
    ("yandex", "hard_delete=false", Some("hard_delete=true")),
];

/// Up to this many files, `look_up` asks for each one. Above, it lists their folder, which takes about a second for
/// 1,000 files, also for those that nobody asked for.
const MOST_SINGLE_LOOKS: usize = 256;
const CONCURRENT_LOOKS: usize = 8;
/// After this, `look_up` lists the folder too. Some storages, such as an old FTP server, list it for each single look.
const SINGLE_LOOKS_LIMIT: Duration = Duration::from_secs(2 * 60);

/// How much of a download is written at once.
const DOWNLOAD_BUFFER_BYTES: usize = 256 * 1024;

/// How long a sync or a password change waits for B2 to log in, and to remove old lists. The next sync does
/// the rest.
const B2_LISTS_LIMIT: Duration = Duration::from_secs(30);
/// How long a sync waits for B2 to remove deleted blobs. The next sync does the rest.
const B2_TRASH_LIMIT: Duration = Duration::from_secs(60);

/// Whether the provider says that this login has no right to delete for good. It may still use the trash, as
/// a content manager on a shared drive of Google.
fn is_refusal(error: &CloudTransportError) -> bool {
    match error {
        CloudTransportError::AuthenticationFailed => true,
        CloudTransportError::RcloneFailed { message } => {
            message.contains("insufficientFilePermissions")
        }
        _ => false,
    }
}

/// Stops `work` with [`CloudTransportError::Timeout`] after `limit`. For work with the API of a cloud, which is short.
async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, CloudTransportError>>,
) -> Result<T, CloudTransportError> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or(Err(CloudTransportError::Timeout))
}

/// Whether the file at this path has the same contents forever. Each blob has a random name of its own.
fn never_changes(remote_path: &str) -> bool {
    let (_, name) = split_path(remote_path);
    name.strip_suffix(".blob")
        .is_some_and(|name| validate_blob_name_uuid_v4(name).is_ok())
}

/// Whether this is a part of one of the vault's own files, which rclone calls `<name>.<eight characters>.partial`
/// until the file is complete.
fn is_partial_upload(remote_path: &str) -> bool {
    let Some((file, letters)) = remote_path
        .strip_suffix(".partial")
        .and_then(|path| path.rsplit_once('.'))
    else {
        return false;
    };
    let is_file_of_the_vault = file == VAULT_HEADER_BLOB_NAME
        || file == MANIFEST_BACKUP_BLOB_NAME
        || is_next_manifest(file)
        || (file.starts_with(BLOB_FOLDER) && never_changes(file));
    is_file_of_the_vault
        && letters.len() == 8
        && letters.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Splits a path into its folder and its name. The folder is empty at the top.
fn split_path(remote_path: &str) -> (&str, &str) {
    remote_path.rsplit_once('/').unwrap_or(("", remote_path))
}

/// The connection to one storage, with its own rclone that has the login only in memory (Decision-015).
///
/// rclone starts at the first use. Dropping the connection stops it.
pub struct RcloneTransport {
    /// `None` for the cloud of somebody who has shared a file. That isn't one of the vault's destinations.
    destination_id: Option<String>,
    /// What the user calls this storage.
    name: String,
    pub(super) connection: Connection,
    /// The folders that are known to be there, relative to the vault's own folder.
    ///
    /// It is locked while one is made: uploads at the same moment would otherwise each make it, and then only the
    /// files in one of them are seen.
    known_folders: tokio::sync::Mutex<HashSet<String>>,
    /// Provider-specific sharing config (e.g. Google Drive SA JSON).
    /// Loaded from the vault DB at session open time; never logged.
    pub(super) sharing_config: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct ListedFile {
    #[serde(rename = "Path")]
    path: String,
    /// `-1` if the provider can't tell it.
    #[serde(rename = "Size", default)]
    size: i64,
}

impl ListedFile {
    fn known_size(&self) -> Option<u64> {
        u64::try_from(self.size).ok()
    }
}

/// Reads one part of an answer of rclone.
fn part_of<T: serde::de::DeserializeOwned>(
    mut answer: serde_json::Value,
    name: &str,
) -> Result<T, CloudTransportError> {
    serde_json::from_value(answer[name].take()).map_err(|error| {
        CloudTransportError::Other(format!("rclone gives another {name}: {error}"))
    })
}

impl RcloneTransport {
    /// Starts rclone if it isn't running, and returns where it listens. When it has ended, nobody does.
    #[cfg(test)]
    pub(crate) async fn address_of_rclone(&self) -> Result<String, CloudTransportError> {
        self.connection
            .run(|rclone| async move { Ok(rclone.address().to_owned()) })
            .await
    }

    /// Prepares the connection to a storage. An error only says that the destination itself is unusable.
    pub fn new(
        binary_path: PathBuf,
        destination: &DestinationSession,
    ) -> Result<Self, CloudTransportError> {
        let folder = match destination.destination_type {
            DestinationType::LocalPath => StorageFolder::parse(&destination.path_prefix)
                .map_err(|error| CloudTransportError::Other(error.to_string()))?
                .for_rclone(),
            DestinationType::Cloud => {
                let folder = compose_storage_path(&destination.bucket, &destination.path_prefix)?;
                // Otherwise rclone first looks for a file with the name of the folder on S3. If the key is wrong, it
                // takes the refusal for one, and says "is a file not a directory".
                match destination.login.has_buckets() && folder.contains('/') {
                    true => format!("{}/", folder.trim_end_matches('/')),
                    false => folder,
                }
            }
        };
        let login = destination.login.clone();
        Ok(Self {
            destination_id: Some(destination.destination_id.clone()),
            name: destination.label.clone(),
            connection: Connection::new(binary_path, login, folder),
            known_folders: tokio::sync::Mutex::default(),
            sharing_config: None,
        })
    }

    /// Prepares the connection to the cloud of somebody who has shared a file. `folder` is the one with that
    /// share, and has the bucket in front if there is one.
    pub(crate) fn new_for_share(binary_path: PathBuf, login: Login, folder: String) -> Self {
        Self {
            destination_id: None,
            name: "The other person's cloud".to_owned(),
            connection: Connection::new(binary_path, login, folder),
            known_folders: tokio::sync::Mutex::default(),
            sharing_config: None,
        }
    }

    /// Attaches a provider-specific sharing configuration to this transport.
    ///
    /// For Google Drive remotes, `config` must be the parsed Service Account JSON object.
    /// This value is never logged; callers must zeroize the source string after calling.
    pub fn with_sharing_config(mut self, config: Option<serde_json::Value>) -> Self {
        self.sharing_config = config;
        self
    }

    /// Returns what the user calls this storage.
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// Stops all work with this connection, and returns when rclone has ended. It can't be used any more.
    pub(super) async fn close(&self) {
        self.connection.close().await;
    }

    /// Splits the vault's folder into the bucket and the path in it, which can be empty. `None` if there
    /// is no bucket.
    pub(super) fn bucket_and_folder(&self) -> Option<(&str, &str)> {
        let path = self.connection.folder();
        let (bucket, folder) = path.split_once('/').unwrap_or((path, ""));
        let folder = folder.trim_end_matches('/');
        (!bucket.is_empty()).then_some((bucket, folder))
    }

    /// Connects to the vault's folder with B2's own API, or returns `None` if the storage isn't
    /// Backblaze B2.
    async fn b2_folder(&self) -> Result<Option<B2Folder>, CloudTransportError> {
        let login = self.connection.login()?;
        let Some((key_id, app_key)) = b2_key(&login) else {
            return Ok(None);
        };
        let (bucket, folder) = self
            .bucket_and_folder()
            .ok_or_else(|| CloudTransportError::Other("the storage has no bucket".to_owned()))?;
        let connect = B2Folder::connect(key_id, app_key, bucket, folder);
        self.with_its_api(B2_LISTS_LIMIT, connect).await.map(Some)
    }

    /// Runs work with the API of the cloud, which doesn't use rclone. A lock stops it too.
    pub(super) async fn with_its_api<T>(
        &self,
        limit: Duration,
        work: impl Future<Output = Result<T, CloudTransportError>>,
    ) -> Result<T, CloudTransportError> {
        self.connection.until_closed(within(limit, work)).await
    }

    /// Forgets which folders there are, so that the next command asks the provider.
    ///
    /// rclone remembers the ID of each folder. If another device puts the folder in the trash, rclone goes on
    /// writing there, and still sees the files.
    async fn forget_folders(&self, rclone: &RunningRclone) -> Result<(), CloudTransportError> {
        let mut known_folders = self.known_folders.lock().await;
        known_folders.clear();
        rclone.call("fscache/clear", json!({})).await.map(drop)
    }

    /// Makes the folder of a file if it isn't known to be there.
    async fn make_folder(
        &self,
        rclone: &RunningRclone,
        folder: &str,
    ) -> Result<(), CloudTransportError> {
        // There, a folder is only a part of the name.
        if self.connection.login()?.has_buckets() {
            return Ok(());
        }
        let mut known_folders = self.known_folders.lock().await;
        if known_folders.contains(folder) {
            return Ok(());
        }
        let input = json!({ "fs": in_storage(self.connection.folder()), "remote": folder });
        rclone.call("operations/mkdir", input).await?;
        known_folders.insert(folder.to_owned());
        Ok(())
    }

    /// Runs the transfer of one file. Tries it once more if it has stood still, but only for a blob.
    ///
    /// Such a connection can be dead without a sign, for example after the computer has changed its network, and a sync
    /// of hours must not fail for that. For a header or a list, somebody waits: a lock, a password change or a new vault.
    async fn transfer<Work>(
        &self,
        remote_path: &str,
        work: impl Fn(std::sync::Arc<RunningRclone>) -> Work,
    ) -> Result<(), CloudTransportError>
    where
        Work: Future<Output = Result<(), CloudTransportError>>,
    {
        match self.connection.run(&work).await {
            Err(CloudTransportError::Timeout) if never_changes(remote_path) => {
                tracing::warn!(remote_path, "a transfer has stood still; trying again");
                self.connection.run(&work).await
            }
            result => result,
        }
    }

    /// Copies one file to the storage, and replaces what is there.
    async fn send(
        &self,
        rclone: &RunningRclone,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        // Otherwise a missing file here would look like one that is missing in the storage.
        tokio::fs::metadata(local_path).await?;
        let (Some(folder), Some(name)) = (local_path.parent(), local_path.file_name()) else {
            return Err(CloudTransportError::Other(
                "the path has no file".to_owned(),
            ));
        };
        self.make_folder(rclone, split_path(remote_path).0).await?;
        let input = json!({
            "srcFs": on_this_computer(folder)?,
            "srcRemote": name.to_string_lossy(),
            "dstFs": in_storage(self.connection.folder()),
            "dstRemote": remote_path,
            // Otherwise rclone skips a file that looks the same, without an error. A new list often has the size
            // of the old one, and some storages keep no times.
            "_config": { "IgnoreTimes": true },
        });
        rclone.call("operations/copyfile", input).await.map(drop)
    }

    /// Reads a file from the storage, and saves it when it is complete. rclone only reads it: if it wrote the
    /// file, it would also save a whole folder with this name, and reserve the space for a file of any size.
    async fn fetch(
        &self,
        rclone: &RunningRclone,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        if !never_changes(remote_path) {
            self.forget_folders(rclone).await?;
        }
        let mut answer = rclone.read(remote_path).await?;
        if answer
            .content_length()
            .is_some_and(|size| size > largest_size)
        {
            return Err(CloudTransportError::TooLarge);
        }
        let part = PartOfAFile::next_to(local_path);
        let file = tokio::fs::File::create(&part.0).await?;
        let mut file = tokio::io::BufWriter::with_capacity(DOWNLOAD_BUFFER_BYTES, file);
        let mut size = 0;
        while let Some(bytes) = rclone.next_part(&mut answer).await? {
            let bytes = bytes.as_ref();
            size += bytes.len() as u64;
            if size > largest_size {
                return Err(CloudTransportError::TooLarge);
            }
            file.write_all(bytes).await?;
        }
        file.flush().await?;
        drop(file);
        rename_when_closed(&part.0, local_path).await?;
        Ok(())
    }

    /// Deletes a file with rclone. `options` say whether it goes to the trash.
    async fn delete_with_rclone(
        &self,
        remote_path: &str,
        options: Option<&str>,
    ) -> Result<(), CloudTransportError> {
        tracing::debug!(remote_path, ?options, "rclone delete");
        let input = json!({
            "fs": in_storage_with(options, self.connection.folder()),
            "remote": remote_path,
        });
        let delete = |rclone: std::sync::Arc<RunningRclone>| {
            let input = input.clone();
            async move { rclone.call("operations/deletefile", input).await }
        };
        self.connection.run(delete).await.map(drop)
    }

    /// Returns the settings for this type of storage in [`TRASH_SETTINGS`].
    fn trash_settings(
        &self,
    ) -> Result<Option<(&'static str, Option<&'static str>)>, CloudTransportError> {
        let login = self.connection.login()?;
        let mut settings = TRASH_SETTINGS.into_iter();
        let settings = settings.find(|(name, ..)| *name == login.storage_type());
        Ok(settings.map(|(_, to_trash, for_good)| (to_trash, for_good)))
    }

    /// Lists the files in a folder, or only those that `filter` lets through.
    async fn list(
        &self,
        rclone: &RunningRclone,
        folder: &str,
        with_subfolders: bool,
        filter: serde_json::Value,
    ) -> Result<Vec<ListedFile>, CloudTransportError> {
        self.forget_folders(rclone).await?;
        let input = json!({
            "fs": in_storage(self.connection.folder()),
            "remote": folder,
            "opt": {
                "recurse": with_subfolders,
                "filesOnly": true,
                "noModTime": true,
                "noMimeType": true,
            },
            "_filter": filter,
        });
        part_of(rclone.call("operations/list", input).await?, "list")
    }

    /// Asks for each file, see [`CloudTransport::look_up`].
    async fn look_for_each(
        &self,
        rclone: &RunningRclone,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        self.forget_folders(rclone).await?;
        let looks = remote_paths.iter().map(|remote_path| async move {
            let input = json!({
                "fs": in_storage(self.connection.folder()),
                "remote": remote_path,
                "opt": { "filesOnly": true, "noModTime": true, "noMimeType": true },
            });
            let answer = rclone.call("operations/stat", input).await?;
            let file: Option<ListedFile> = part_of(answer, "item")?;
            let found = file.map(|file| (remote_path.clone(), file.known_size()));
            Ok::<_, CloudTransportError>(found)
        });
        // Collected first, because the compiler can't tell that a closure in the stream may move between threads.
        let looks: Vec<_> = looks.collect();
        let found: Vec<_> = futures_util::stream::iter(looks)
            .buffer_unordered(CONCURRENT_LOOKS)
            .try_collect()
            .await?;
        Ok(found.into_iter().flatten().collect())
    }

    /// Lists the folders of the files, see [`CloudTransport::look_up`].
    async fn look_in_their_folders(
        &self,
        rclone: &RunningRclone,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        let wanted: HashSet<&str> = remote_paths.iter().map(String::as_str).collect();
        let folders: HashSet<&str> = wanted.iter().map(|path| split_path(path).0).collect();
        let mut found = HashMap::new();
        for folder in folders {
            let files = match self.list(rclone, folder, false, json!({})).await {
                Err(CloudTransportError::NotFound) => continue,
                files => files?,
            };
            let files = files.into_iter();
            found.extend(
                files
                    .filter(|file| wanted.contains(&*file.path))
                    .map(|file| (file.path.clone(), file.known_size())),
            );
        }
        Ok(found)
    }

    /// Removes the parts of files that rclone has left in these folders because it was stopped during an upload.
    /// Only some storages have them, such as folders and SFTP. The others only show complete files.
    ///
    /// Not those from the last hour, because another device can be sending the file right now.
    async fn remove_partial_uploads(&self, folders: &[&str]) -> Result<(), CloudTransportError> {
        let find = |rclone: std::sync::Arc<RunningRclone>| async move {
            let input = json!({ "fs": in_storage(self.connection.folder()) });
            let features = rclone.call("operations/fsinfo", input).await?;
            if features["Features"]["PartialUploads"] != true {
                return Ok(Vec::new());
            }
            let mut left = Vec::new();
            for folder in folders {
                let filter = json!({ "MinAge": "1h", "IncludeRule": ["*.partial"] });
                match self.list(&rclone, folder, false, filter).await {
                    Err(CloudTransportError::NotFound) => {}
                    files => left.extend(files?),
                }
            }
            left.retain(|file| is_partial_upload(&file.path));
            Ok(left)
        };
        for file in self.connection.run(find).await? {
            match self.delete_with_rclone(&file.path, None).await {
                Err(CloudTransportError::NotFound) => {}
                result => result?,
            }
        }
        Ok(())
    }
}

/// A download that isn't complete yet. Dropping it removes the file, also when the download is stopped halfway: a
/// part of a blob under its real name would be taken for the whole one.
struct PartOfAFile(PathBuf);

impl PartOfAFile {
    fn next_to(path: &Path) -> Self {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{:08x}.partial", rand::random::<u32>()));
        Self(name.into())
    }
}

impl Drop for PartOfAFile {
    fn drop(&mut self) {
        // It isn't there any more if it was complete.
        let _ = std::fs::remove_file(&self.0);
    }
}

#[async_trait]
impl CloudTransport for RcloneTransport {
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        let remote_path = validate_remote_path(remote_path)?;
        tracing::debug!(remote_path, "rclone upload");
        let send = |rclone: std::sync::Arc<RunningRclone>| async move {
            self.send(&rclone, local_path, remote_path).await
        };
        self.transfer(remote_path, send).await
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        let remote_path = validate_remote_path(remote_path)?;
        // rclone would make a web page with the names of the files in it.
        if remote_path.ends_with('/') {
            return Err(CloudTransportError::NotFound);
        }
        tracing::debug!(remote_path, largest_size, "rclone download");
        let fetch = |rclone: std::sync::Arc<RunningRclone>| async move {
            self.fetch(&rclone, remote_path, local_path, largest_size)
                .await
        };
        self.transfer(remote_path, fetch).await
    }

    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        let remote_path = validate_remote_path(remote_path)?;
        let (result, belongs_in_trash) = match self.b2_folder().await {
            // rclone only deletes the newest version on B2, also with `--b2-hard-delete`. The one before it
            // could be read again then.
            Ok(Some(folder)) => {
                let deletion = delete_all_versions(&folder, remote_path);
                let result = self.with_its_api(B2_LISTS_LIMIT, deletion).await;
                // The next sync also finds hidden lists, so it is always right to hide the file.
                let is_left = matches!(&result, Err(error) if !matches!(error, CloudTransportError::NotFound));
                (result, is_left)
            }
            Ok(None) => {
                let for_good = self.trash_settings()?.and_then(|(_, for_good)| for_good);
                let result = self.delete_with_rclone(remote_path, for_good).await;
                // After any other error the file stays, so that the next sync finds it and can still
                // delete it for good. Nothing looks for it in the trash.
                let is_refused = result.as_ref().is_err_and(is_refusal);
                (result, is_refused)
            }
            Err(error) => {
                let is_refused = is_refusal(&error);
                (Err(error), is_refused)
            }
        };
        if belongs_in_trash && let Err(error) = self.move_to_trash(remote_path).await {
            tracing::debug!(%error, "the file can't be moved to the trash either");
        }
        result
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        let remote_path = validate_remote_path(remote_path)?;
        let to_trash = self.trash_settings()?.map(|(to_trash, _)| to_trash);
        self.delete_with_rclone(remote_path, to_trash).await
    }

    async fn remove_old_lists(&self) -> Result<(), CloudTransportError> {
        match self.b2_folder().await? {
            Some(folder) => {
                let removal = b2_versions::remove_old_lists(&folder);
                self.with_its_api(B2_LISTS_LIMIT, removal).await
            }
            None => {
                let folders = ["", MANIFEST_FOLDER.trim_end_matches('/')];
                self.remove_partial_uploads(&folders).await
            }
        }
    }

    async fn empty_trash(
        &self,
        start: Option<&str>,
    ) -> Result<Option<String>, CloudTransportError> {
        match self.b2_folder().await? {
            Some(folder) => {
                let removal = b2_versions::empty_trash(&folder, start, B2_TRASH_LIMIT);
                self.connection.until_closed(removal).await
            }
            None => {
                let folder = BLOB_FOLDER.trim_end_matches('/');
                self.remove_partial_uploads(&[folder]).await?;
                Ok(None)
            }
        }
    }

    async fn look_up(
        &self,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        for remote_path in remote_paths {
            validate_remote_path(remote_path)?;
        }
        let look = |rclone: std::sync::Arc<RunningRclone>| async move {
            if remote_paths.len() <= MOST_SINGLE_LOOKS {
                let looks = self.look_for_each(&rclone, remote_paths);
                if let Ok(found) = tokio::time::timeout(SINGLE_LOOKS_LIMIT, looks).await {
                    return found;
                }
            }
            self.look_in_their_folders(&rclone, remote_paths).await
        };
        self.connection.run(look).await
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        let folder = validate_remote_prefix(remote_prefix)?.trim_end_matches('/');
        let list = |rclone: std::sync::Arc<RunningRclone>| async move {
            self.list(&rclone, folder, true, json!({})).await
        };
        let files = self.connection.run(list).await?;
        let mut paths: Vec<String> = files.into_iter().map(|file| file.path).collect();
        paths.sort_unstable();
        Ok(paths)
    }

    fn destination_id(&self) -> Option<&str> {
        self.destination_id.as_deref()
    }

    async fn ensure_container(&self) -> Result<(), CloudTransportError> {
        let has_buckets = self.connection.login()?.has_buckets();
        let container = match self.bucket_and_folder() {
            Some((bucket, _)) if has_buckets => bucket,
            _ => "",
        };
        let make = |rclone: std::sync::Arc<RunningRclone>| async move {
            let input = json!({ "fs": in_storage(container), "remote": "" });
            rclone.call("operations/mkdir", input).await.map(drop)
        };
        match self.connection.run(make).await {
            Err(CloudTransportError::RcloneFailed { message })
                if message.contains("already_exists")
                    || message
                        .to_ascii_lowercase()
                        .contains("bucket name is already in use") =>
            {
                Err(CloudTransportError::BucketNameTaken)
            }
            result => result,
        }
    }

    async fn generate_share_credentials(
        &self,
        path_prefix: &str,
        ttl_seconds: u32,
    ) -> Result<Option<serde_json::Value>, CloudTransportError> {
        self.make_share_login(path_prefix, ttl_seconds)
            .await
            .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncBufReadExt;

    use crate::platform::program_of_the_app::ProgramOfTheApp;
    use crate::storage::cloud::VAULT_HEADER_BLOB_NAME;
    use crate::tests::bundled_rclone::bundled_rclone;

    const BLOB: &str = "vault/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa.blob";

    fn connect_to(folder: &Path) -> RcloneTransport {
        let folder = StorageFolder::parse(folder.to_str().unwrap()).unwrap();
        RcloneTransport::new_for_share(bundled_rclone(), Login::for_folder(), folder.for_rclone())
    }

    fn destination(bucket: &str, path_prefix: &str) -> DestinationSession {
        DestinationSession {
            destination_id: "dest-1".to_owned(),
            label: "primary".to_owned(),
            destination_type: DestinationType::Cloud,
            login: Login::new("b2", []),
            bucket: bucket.to_owned(),
            path_prefix: path_prefix.to_owned(),
            is_primary: true,
            device_id: None,
        }
    }

    /// B2 can stop answering just after a password change, and the lock waits for that change.
    #[tokio::test(start_paused = true)]
    async fn test_work_on_b2_stops_at_its_limit() {
        let never = std::future::pending::<Result<(), CloudTransportError>>();
        let result = within(B2_LISTS_LIMIT, never).await;
        assert!(matches!(result, Err(CloudTransportError::Timeout)));
        assert!(within(B2_LISTS_LIMIT, async { Ok(()) }).await.is_ok());
    }

    /// A login that may not delete for good must not leave an old list in the folder. But after a short
    /// problem the list must stay there, because nothing looks for it in the trash.
    #[test]
    fn test_only_a_missing_right_sends_a_list_to_the_trash() {
        let google_says = |reason: &str| CloudTransportError::RcloneFailed {
            message: format!("googleapi: Error 403: some text, {reason}"),
        };
        for (error, expected) in [
            (google_says("insufficientFilePermissions"), true),
            (CloudTransportError::AuthenticationFailed, true),
            // The next sync can still delete it for good.
            (google_says("userRateLimitExceeded"), false),
            (CloudTransportError::NotFound, false),
        ] {
            assert_eq!(is_refusal(&error), expected, "{error:?}");
        }
    }

    /// With a wrong name, rclone would ignore the setting without an error, and a list would go to the trash. And a
    /// new version of rclone can know another storage with a trash.
    #[tokio::test]
    async fn test_trash_settings_are_those_that_rclone_has() {
        let (binary_path, login) = (bundled_rclone(), Login::for_folder());
        let start =
            RunningRclone::start(&binary_path, &login, "", |_| {}, std::sync::Arc::new(|| {}));
        let rclone = start.await.unwrap();
        let answer = rclone.call("config/providers", json!({})).await.unwrap();
        let mut found = Vec::new();
        for provider in answer["providers"].as_array().unwrap() {
            for option in provider["Options"].as_array().unwrap() {
                let name = option["Name"].as_str().unwrap();
                if ["use_trash", "hard_delete"].contains(&name) {
                    found.push((provider["Prefix"].as_str().unwrap(), name));
                }
            }
        }
        found.sort_unstable();

        let expected = TRASH_SETTINGS.map(|(storage_type, to_trash, for_good)| {
            let (name, value) = to_trash.split_once('=').unwrap();
            let opposite = if value == "true" { "false" } else { "true" };
            // On B2, the app deletes for good without rclone.
            let is_right = for_good.map_or(storage_type == "b2", |for_good| {
                for_good == format!("{name}={opposite}")
            });
            assert!(is_right, "{storage_type}");
            (storage_type, name)
        });
        assert_eq!(found, expected);
    }

    /// Whatever the other person puts in the cloud, at most one file of the allowed size arrives.
    #[tokio::test]
    async fn test_only_files_up_to_the_limit_are_downloaded() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        std::fs::create_dir_all(path("cloud/folder.blob/more")).unwrap();
        std::fs::create_dir(path("local")).unwrap();
        let transport = connect_to(&path("cloud"));
        let local_path = path("local/fetched");

        // A receipt, and a chunk of the smallest and of the usual size.
        for limit in [4096, 131_072 + 40, 4_194_304 + 40] {
            for (size, is_allowed) in [
                (0, true),
                (limit - 1, true),
                (limit, true),
                (limit + 1, false),
                (limit * 5, false),
            ] {
                let contents: Vec<u8> = (0..size).map(|index| (index / 7) as u8).collect();
                std::fs::write(path("cloud/a.blob"), &contents).unwrap();

                let result = transport
                    .download_blob("a.blob", &local_path, limit as u64)
                    .await;

                let what = format!("{size} bytes with a limit of {limit}: {result:?}");
                if is_allowed {
                    assert!(result.is_ok(), "{what}");
                    assert!(std::fs::read(&local_path).unwrap() == contents, "{what}");
                    std::fs::remove_file(&local_path).unwrap();
                } else {
                    assert!(
                        matches!(result, Err(CloudTransportError::TooLarge)),
                        "{what}"
                    );
                }
                let left = std::fs::read_dir(path("local")).unwrap().count();
                assert_eq!(left, 0, "{what}");
            }
        }

        // A folder in the place of a file. Its files must not be copied, and neither a page with their names.
        std::fs::write(path("cloud/folder.blob/one.exe"), "one").unwrap();
        for (name, is_missing) in [
            ("b.blob", true),
            ("folder.blob/", true),
            ("folder.blob", false),
        ] {
            let result = transport.download_blob(name, &local_path, 100_000).await;
            let is_not_found = matches!(result, Err(CloudTransportError::NotFound));
            assert!(result.is_err(), "{name}");
            assert_eq!(is_not_found, is_missing, "{name}");
            assert_eq!(std::fs::read_dir(path("local")).unwrap().count(), 0);
        }
    }

    /// A part of a blob in the vault's folder would be taken for the whole one.
    #[tokio::test]
    async fn test_download_that_is_stopped_halfway_leaves_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let cloud = folder.path().join("cloud");
        let local = folder.path().join("local");
        std::fs::create_dir(&cloud).unwrap();
        std::fs::create_dir(&local).unwrap();
        std::fs::File::create(cloud.join("large"))
            .and_then(|file| file.set_len(2 << 30))
            .unwrap();
        let transport = connect_to(&cloud);
        let is_downloading = || std::fs::read_dir(&local).unwrap().count() > 0;

        let local_path = local.join("fetched");
        let download = transport.download_blob("large", &local_path, u64::MAX);
        let begun = async {
            while !is_downloading() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            _ = download => panic!("it must still be running"),
            () = begun => {}
        }

        assert!(!is_downloading(), "a part is left");
    }

    #[tokio::test]
    async fn test_transfer_that_stood_still_is_tried_again_only_for_a_blob() {
        let folder = tempfile::tempdir().unwrap();
        let transport = connect_to(folder.path());
        for (remote_path, expected) in [(BLOB, 2), (VAULT_HEADER_BLOB_NAME, 1)] {
            let tries = std::sync::atomic::AtomicU32::new(0);
            let stands_still = |_| {
                tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                std::future::ready(Err(CloudTransportError::Timeout))
            };
            let result = transport.transfer(remote_path, stands_still).await;
            assert!(matches!(result, Err(CloudTransportError::Timeout)));
            assert_eq!(tries.into_inner(), expected, "{remote_path}");
        }
    }

    #[tokio::test]
    async fn test_missing_file_on_this_computer_is_not_one_that_the_storage_misses() {
        let folder = tempfile::tempdir().unwrap();
        let transport = connect_to(folder.path());
        let result = transport
            .upload_blob(&folder.path().join("none"), BLOB)
            .await;
        assert!(
            matches!(result, Err(CloudTransportError::IoError(_))),
            "{result:?}"
        );
    }

    /// rclone leaves them when it is stopped by a lock or a crash. An old password would still open such a list.
    #[tokio::test]
    async fn test_old_parts_of_uploads_are_removed_and_nothing_else() {
        let folder = tempfile::tempdir().unwrap();
        for name in ["vault", "manifest"] {
            std::fs::create_dir(folder.path().join(name)).unwrap();
        }
        let two_hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        let save = |name: &str, is_old: bool| {
            let file = std::fs::File::create(folder.path().join(name)).unwrap();
            if is_old {
                file.set_modified(two_hours_ago).unwrap();
            }
        };
        let part_of = |name: &str| format!("{name}.0123abcd.partial");
        let next_manifest = "manifest/manifest-backup-0123456789abcdef.blob";
        let removed = [
            part_of(VAULT_HEADER_BLOB_NAME),
            part_of(MANIFEST_BACKUP_BLOB_NAME),
            part_of(next_manifest),
            part_of(BLOB),
        ];
        removed.iter().for_each(|name| save(name, true));
        // Another device can be sending this one right now.
        let recent = part_of("vault/bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb.blob");
        save(&recent, false);
        let mut kept = vec![recent];
        for name in [
            BLOB,
            VAULT_HEADER_BLOB_NAME,
            "notes.0123abcd.partial",
            "vault/film.partial",
        ] {
            save(name, true);
            kept.push(name.to_owned());
        }
        let transport = connect_to(folder.path());

        transport.remove_old_lists().await.unwrap();
        assert_eq!(transport.empty_trash(None).await.unwrap(), None);

        kept.sort_unstable();
        assert_eq!(transport.list_blobs("").await.unwrap(), kept);
    }

    #[test]
    fn test_bucket_and_folder_are_split_wherever_the_user_wrote_them() {
        for (bucket, path_prefix, expected) in [
            ("bucket", "folder/vault", Some(("bucket", "folder/vault"))),
            ("bucket", "", Some(("bucket", ""))),
            ("", "bucket/folder", Some(("bucket", "folder"))),
            ("", "", None),
        ] {
            let destination = destination(bucket, path_prefix);
            let transport = RcloneTransport::new("rclone".into(), &destination).unwrap();
            assert_eq!(transport.bucket_and_folder(), expected);
        }
    }

    #[test]
    fn test_unusable_destination_is_refused() {
        let mut parent_folder = destination("", "/home/user/../../etc/passwd");
        parent_folder.destination_type = DestinationType::LocalPath;
        for destination in [destination("bucket", "/vault"), parent_folder] {
            let result = RcloneTransport::new("rclone".into(), &destination);
            assert!(matches!(result, Err(CloudTransportError::Other(_))));
        }
    }

    #[tokio::test]
    async fn test_unsafe_paths_are_refused_before_rclone_starts() {
        let destination = destination("bucket", "vault");
        let transport = RcloneTransport::new("no-rclone-here".into(), &destination).unwrap();
        let path = "../vault/a.blob";
        let results = [
            transport.upload_blob(Path::new("a"), path).await,
            transport.download_blob(path, Path::new("a"), 1).await,
            transport.move_to_trash(path).await,
            transport.look_up(&[path.to_owned()]).await.map(drop),
            transport.list_blobs(path).await.map(drop),
        ];
        for result in results {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("remote path rejected"), "{error}");
        }
    }

    /// rclone said "is a file not a directory" for a wrong key, and the user looked for a file.
    #[tokio::test]
    async fn test_wrong_s3_key_is_a_refused_login() {
        let cloud = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(cloud.path().join("bucket/vault")).unwrap();
        let folder = cloud.path().to_str().unwrap();
        let arguments = [
            "serve",
            "s3",
            "--auth-key",
            "id-of-the-key,right-secret",
            "--addr",
            "127.0.0.1:0",
            folder,
        ];
        let (_server, log) =
            ProgramOfTheApp::start(&bundled_rclone(), &arguments, "RCLONE_", &[]).unwrap();
        let mut log = tokio::io::BufReader::new(log).lines();
        let endpoint = loop {
            let line = log
                .next_line()
                .await
                .unwrap()
                .expect("the server must start");
            if let Some((_, rest)) = line.split_once("http://127.0.0.1:") {
                let port: String = rest.chars().take_while(char::is_ascii_digit).collect();
                break format!("http://127.0.0.1:{port}");
            }
        };

        for (secret, is_right) in [("right-secret", true), ("wrong-secret", false)] {
            let mut destination = destination("bucket", "vault");
            let settings = [
                ("provider", "Rclone"),
                ("endpoint", &*endpoint),
                ("access_key_id", "id-of-the-key"),
                ("secret_access_key", secret),
            ];
            destination.login = Login::new("s3", settings);
            let transport = RcloneTransport::new(bundled_rclone(), &destination).unwrap();
            let local_path = cloud.path().join("fetched");
            let read = transport.download_blob(VAULT_HEADER_BLOB_NAME, &local_path, 100);
            for result in [read.await, transport.list_blobs("").await.map(drop)] {
                let is_refused = matches!(result, Err(CloudTransportError::AuthenticationFailed));
                assert_eq!(is_refused, !is_right, "{secret}: {result:?}");
            }
        }
    }
}
