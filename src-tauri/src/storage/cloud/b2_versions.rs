//! Old versions of files on Backblaze B2.
//!
//! B2 keeps every version of a file. An upload with the same name is a new version, and a deleted file
//! only gets a marker that hides it. Both stay forever, so a replaced password would still open an old
//! list of files, and the user pays for all of it. Other providers empty their trash themselves.
//!
//! The newest version of a file may only be deleted after all others. Otherwise B2 shows the one before it
//! again.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{FuturesUnordered, StreamExt};
use reqwest::Client;

use super::CloudTransportError;
use super::backup::BLOB_FOLDER;
use super::key_upload::{MANIFEST_FOLDER, is_next_manifest};
use super::manifest_backup::MANIFEST_BACKUP_BLOB_NAME;
use super::sync::validate_vault_blob_remote_path;
use super::vault_header_io::VAULT_HEADER_BLOB_NAME;
use crate::sharing::b2_api::{
    B2ApiError, B2Auth, B2ListPosition, B2Login, b2_authorize_account_v4, b2_delete_file_version,
    b2_get_bucket_id, b2_list_file_versions,
};
use crate::storage::validation::validate_blob_name_uuid_v4;

/// How long a deleted blob can be brought back, in milliseconds. The same as in Google Drive's trash.
const TRASH_PERIOD_MILLISECONDS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Folder with the copies for shares, relative to the vault's own folder.
const SHARED_FOLDER: &str = "shared/";
/// The folders with blobs, sorted by name, because [`empty_trash`] goes on from a name.
const TRASH_FOLDERS: [&str; 2] = [SHARED_FOLDER, BLOB_FOLDER];

const CONCURRENT_DELETIONS: usize = 8;

/// The longest time that one call to B2 may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a call is made before its error counts.
const MAX_TRIES: u32 = 5;
/// The wait after the first failure. It doubles every time.
const FIRST_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_secs(1)
};
/// B2 can ask for a longer wait, but the user shouldn't have to.
const MAX_WAIT: Duration = Duration::from_secs(30);

/// One version of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileVersion {
    /// Relative to the vault's own folder.
    path: String,
    id: String,
    /// Whether this is the marker of a deleted file. It has no contents.
    hides_file: bool,
    /// By B2's clock, in milliseconds since 1970.
    made_at: i64,
}

pub(super) struct VersionPage {
    /// Sorted by path, and the versions of one file from new to old.
    versions: Vec<FileVersion>,
    /// Where the next page starts, relative to the vault's own folder. `None` on the last one.
    next: Option<B2ListPosition>,
}

/// A vault's folder in a storage that keeps old versions.
#[async_trait]
pub(super) trait VersionedFolder: Send + Sync {
    /// Lists the versions of all files whose path starts with `prefix`.
    async fn list_versions(
        &self,
        prefix: &str,
        start: Option<&B2ListPosition>,
    ) -> Result<VersionPage, CloudTransportError>;

    /// Deletes one version for good. One that is already gone is not an error.
    async fn delete_version(&self, version: &FileVersion) -> Result<(), CloudTransportError>;
}

/// What happens to a file's versions that were replaced or deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OldVersions {
    /// They are removed at once, because a replaced password can open them.
    Removed,
    /// They stay as long as in a trash, as a safety net.
    KeptForAWhile,
}

/// Returns what happens to the old versions of this file, or `None` if it isn't one of the app's files.
/// The folder can hold files of the user, and it can be the whole bucket.
fn old_versions_of(path: &str) -> Option<OldVersions> {
    if path == VAULT_HEADER_BLOB_NAME || path == MANIFEST_BACKUP_BLOB_NAME || is_next_manifest(path)
    {
        return Some(OldVersions::Removed);
    }
    let is_shared = path
        .strip_prefix(SHARED_FOLDER)
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(share_id, _)| validate_blob_name_uuid_v4(share_id).is_ok());
    (is_shared || validate_vault_blob_remote_path(path).is_ok())
        .then_some(OldVersions::KeptForAWhile)
}

/// The versions of one file that can go.
#[derive(Debug, Default, PartialEq, Eq)]
struct ExpiredVersions {
    /// A newer version is there, so none of them can be read again, whatever goes first. The one that was
    /// replaced last comes first, because the password that was just changed opens it. Then from old to
    /// new, because a bucket can lock new versions for some time.
    older: Vec<FileVersion>,
    /// The newest version of the file, if that can go too. Only when all others are gone.
    newest: Option<FileVersion>,
}

/// Returns which versions of one file can go. `versions` are all of them, from new to old.
fn expired_versions(versions: &[FileVersion], b2_time: i64) -> ExpiredVersions {
    let Some((newest, older)) = versions.split_first() else {
        return ExpiredVersions::default();
    };
    let Some(rule) = old_versions_of(&newest.path) else {
        return ExpiredVersions::default();
    };
    let is_expired = |old_since: i64| {
        rule == OldVersions::Removed
            || b2_time.saturating_sub(old_since) >= TRASH_PERIOD_MILLISECONDS
    };
    // A version is old from the moment that the next one was made.
    let mut older: Vec<FileVersion> = versions
        .iter()
        .zip(older)
        .rev()
        .filter(|(newer, _)| is_expired(newer.made_at))
        .map(|(_, version)| version.clone())
        .collect();
    let replaced_last = older.len().min(1);
    older.rotate_right(replaced_last);
    ExpiredVersions {
        older,
        // The marker of a deleted file goes together with what it hides.
        newest: (newest.hides_file && is_expired(newest.made_at)).then(|| newest.clone()),
    }
}

/// Deletes versions, several at a time. Returns the paths of the files with a version that couldn't be
/// deleted, and saves why in `last_error`. All of them are tried: a bucket can lock some for a while.
async fn delete_side_by_side(
    folder: &dyn VersionedFolder,
    versions: Vec<FileVersion>,
    last_error: &mut Option<CloudTransportError>,
) -> HashSet<String> {
    let delete = |version: FileVersion| async move {
        let result = folder.delete_version(&version).await;
        result.map_err(|error| (version.path, error))
    };
    let mut waiting = versions.into_iter();
    let mut running: FuturesUnordered<_> = waiting
        .by_ref()
        .take(CONCURRENT_DELETIONS)
        .map(delete)
        .collect();
    let mut failed_paths = HashSet::new();
    while let Some(result) = running.next().await {
        if let Err((path, error)) = result {
            *last_error = Some(error);
            failed_paths.insert(path);
        }
        running.extend(waiting.next().map(delete));
    }
    failed_paths
}

/// Deletes the expired versions of many files. The newest version of a file stays if an older one could
/// not be deleted, because that one could be read again otherwise.
async fn delete_expired(
    folder: &dyn VersionedFolder,
    files: Vec<ExpiredVersions>,
    last_error: &mut Option<CloudTransportError>,
) {
    let mut older = Vec::new();
    let mut newest = Vec::new();
    for file in files {
        older.extend(file.older);
        newest.extend(file.newest);
    }
    let failed_paths = delete_side_by_side(folder, older, last_error).await;
    newest.retain(|version| !failed_paths.contains(&version.path));
    delete_side_by_side(folder, newest, last_error).await;
}

/// Deletes the versions under `prefix` that can go. `b2_time` is the time of B2.
///
/// Starts at `reached` if that is a path under `prefix`, and saves there how far it is. It can stop at any
/// moment: no file becomes visible again, and it can go on from there.
///
/// Returns the last error of a version that couldn't be deleted.
///
/// # Errors
///
/// If the versions can't be listed.
async fn delete_expired_under(
    folder: &dyn VersionedFolder,
    prefix: &str,
    b2_time: i64,
    reached: &mut String,
) -> Result<Option<CloudTransportError>, CloudTransportError> {
    let mut last_error = None;
    let mut start = reached.starts_with(prefix).then(|| B2ListPosition {
        file_name: reached.clone(),
        file_id: None,
    });
    let mut versions_of_file: Vec<FileVersion> = Vec::new();
    loop {
        let page = folder.list_versions(prefix, start.as_ref()).await?;
        let mut expired = Vec::new();
        for version in page.versions {
            if versions_of_file
                .last()
                .is_some_and(|newer| newer.path != version.path)
            {
                expired.push(expired_versions(&versions_of_file, b2_time));
                versions_of_file.clear();
            }
            versions_of_file.push(version);
        }
        // The versions of the last file can go on on the next page.
        if page.next.is_none() {
            expired.push(expired_versions(&versions_of_file, b2_time));
        }
        delete_expired(folder, expired, &mut last_error).await;
        start = page.next;
        if start.is_none() {
            return Ok(last_error);
        }
        if let Some(version) = versions_of_file.last() {
            reached.clone_from(&version.path);
        }
    }
}

/// Removes every header and list that was replaced or deleted. A replaced password still opens them.
///
/// # Errors
///
/// If a version couldn't be deleted.
pub(super) async fn remove_old_lists(
    folder: &dyn VersionedFolder,
) -> Result<(), CloudTransportError> {
    let mut from_the_start = [String::new(), String::new()];
    let [headers, lists] = &mut from_the_start;
    // Both are tried, also if one fails.
    let headers = delete_expired_under(folder, VAULT_HEADER_BLOB_NAME, i64::MIN, headers).await;
    let lists = delete_expired_under(folder, MANIFEST_FOLDER, i64::MIN, lists).await;
    headers?.or(lists?).map_or(Ok(()), Err)
}

/// Removes the blobs that were deleted 30 days ago or earlier, also those of shares.
///
/// Call it after the list was sent, because that tells what time it is for B2. The clock of the computer
/// can be wrong. Without a list, nothing is removed.
///
/// `start` is what the last call has returned. Returns where the next one must go on if `limit` wasn't
/// enough for the whole folder. Blobs that can't be deleted are only logged, because they do no harm.
///
/// # Errors
///
/// If the versions can't be listed.
pub(super) async fn empty_trash(
    folder: &dyn VersionedFolder,
    start: Option<&str>,
    limit: Duration,
) -> Result<Option<String>, CloudTransportError> {
    let mut reached = start.unwrap_or(TRASH_FOLDERS[0]).to_owned();
    match tokio::time::timeout(limit, delete_old_blobs(folder, &mut reached)).await {
        Ok(result) => result.map(|()| None),
        Err(_) => Ok(Some(reached)),
    }
}

/// Does the work of [`empty_trash`], from `reached`. Saves there how far it is.
async fn delete_old_blobs(
    folder: &dyn VersionedFolder,
    reached: &mut String,
) -> Result<(), CloudTransportError> {
    let lists = folder
        .list_versions(MANIFEST_BACKUP_BLOB_NAME, None)
        .await?;
    let Some(newest_list) = lists
        .versions
        .first()
        .filter(|version| version.path == MANIFEST_BACKUP_BLOB_NAME)
    else {
        return Ok(());
    };
    for prefix in TRASH_FOLDERS {
        let is_done = !reached.starts_with(prefix) && reached.as_str() > prefix;
        if is_done {
            continue;
        }
        let last_error = delete_expired_under(folder, prefix, newest_list.made_at, reached).await?;
        if let Some(error) = last_error {
            tracing::warn!(prefix, %error, "could not remove all deleted blobs");
        }
    }
    Ok(())
}

/// Deletes all versions of one file for good.
///
/// If it stops halfway, the newest version is still there, so it can be tried again.
///
/// # Errors
///
/// [`CloudTransportError::NotFound`] if the file wasn't there or was hidden. What was left of it is gone
/// then too.
pub(super) async fn delete_all_versions(
    folder: &dyn VersionedFolder,
    path: &str,
) -> Result<(), CloudTransportError> {
    let mut versions = Vec::new();
    let mut start = None;
    loop {
        let page = folder.list_versions(path, start.as_ref()).await?;
        // Names that only start with the path belong to other files. They come after it.
        let has_other_files = page.versions.iter().any(|version| version.path != path);
        versions.extend(
            page.versions
                .into_iter()
                .filter(|version| version.path == path),
        );
        start = page.next;
        if start.is_none() || has_other_files {
            break;
        }
    }
    let older = versions.split_off(versions.len().min(1));
    let newest = versions.pop();
    let was_there = newest.as_ref().is_some_and(|newest| !newest.hides_file);
    let mut last_error = None;
    let file = ExpiredVersions { older, newest };
    delete_expired(folder, vec![file], &mut last_error).await;
    if let Some(error) = last_error {
        return Err(error);
    }
    if was_there {
        Ok(())
    } else {
        Err(CloudTransportError::NotFound)
    }
}

/// Returns the ID of the bucket, if the login says it. Asking B2 for it needs a right that a key for one
/// bucket may not have.
///
/// # Errors
///
/// If the login may not delete files. Everything here is about that.
fn bucket_id_from(login: &B2Login, bucket: &str) -> Result<Option<String>, CloudTransportError> {
    if !login
        .capabilities
        .iter()
        .any(|right| right == "deleteFiles")
    {
        tracing::warn!("the application key for Backblaze B2 has no right to delete files");
        return Err(CloudTransportError::AuthenticationFailed);
    }
    let mut buckets = login.buckets.iter();
    let found = buckets.find(|found| found.name.as_deref() == Some(bucket));
    Ok(found.map(|found| found.id.clone()))
}

/// The vault's folder in a real bucket.
pub(super) struct B2Folder {
    client: Client,
    auth: B2Auth,
    bucket_id: String,
    /// Full name of the folder with a slash at the end, or empty if the vault has the whole bucket.
    folder: String,
}

impl B2Folder {
    /// Logs in to B2. `folder` is the vault's own folder in the bucket, and may be empty.
    ///
    /// # Errors
    ///
    /// Also if the login may not delete files. Everything here is about that.
    pub(super) async fn connect(
        key_id: &str,
        app_key: &str,
        bucket: &str,
        folder: &str,
    ) -> Result<Self, CloudTransportError> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|error| transport_error(error.into()))?;
        let login = with_retries(|| b2_authorize_account_v4(&client, key_id, app_key)).await?;
        let bucket_id = bucket_id_from(&login, bucket)?;
        let auth = login.auth;
        let bucket_id = match bucket_id {
            Some(bucket_id) => bucket_id,
            None => with_retries(|| b2_get_bucket_id(&client, &auth, bucket)).await?,
        };
        let folder = match folder.trim_matches('/') {
            "" => String::new(),
            name => format!("{name}/"),
        };
        Ok(Self {
            client,
            auth,
            bucket_id,
            folder,
        })
    }
}

#[async_trait]
impl VersionedFolder for B2Folder {
    async fn list_versions(
        &self,
        prefix: &str,
        start: Option<&B2ListPosition>,
    ) -> Result<VersionPage, CloudTransportError> {
        let prefix = format!("{}{prefix}", self.folder);
        let start = start.map(|start| B2ListPosition {
            file_name: format!("{}{}", self.folder, start.file_name),
            file_id: start.file_id.clone(),
        });
        let start = start.as_ref();
        let page = with_retries(|| {
            b2_list_file_versions(&self.client, &self.auth, &self.bucket_id, &prefix, start)
        })
        .await?;
        let next = page.next.and_then(|next| {
            Some(B2ListPosition {
                file_name: next.file_name.strip_prefix(&self.folder)?.to_owned(),
                file_id: next.file_id,
            })
        });
        let versions = page
            .versions
            .into_iter()
            // An upload that isn't finished can't be read, and a folder isn't a file.
            .filter(|version| !matches!(version.action.as_str(), "start" | "folder"))
            .filter_map(|version| {
                Some(FileVersion {
                    path: version.file_name.strip_prefix(&self.folder)?.to_owned(),
                    id: version.file_id?,
                    hides_file: version.action == "hide",
                    made_at: version.upload_timestamp,
                })
            })
            .collect();
        Ok(VersionPage { versions, next })
    }

    async fn delete_version(&self, version: &FileVersion) -> Result<(), CloudTransportError> {
        let name = format!("{}{}", self.folder, version.path);
        with_retries(|| b2_delete_file_version(&self.client, &self.auth, &name, &version.id)).await
    }
}

/// Makes a call to B2, and makes it again if B2 is busy or can't be reached. A short problem would
/// otherwise leave an old list there.
///
/// Only for calls that do no harm if they arrive twice.
async fn with_retries<T, Answer>(call: impl Fn() -> Answer) -> Result<T, CloudTransportError>
where
    Answer: Future<Output = Result<T, B2ApiError>>,
{
    let mut wait = FIRST_WAIT;
    for _ in 1..MAX_TRIES {
        let asked_wait = match call().await {
            Err(B2ApiError::Busy { wait, .. }) => wait,
            Err(B2ApiError::Request(_)) => None,
            result => return result.map_err(transport_error),
        };
        tokio::time::sleep(asked_wait.unwrap_or(wait).min(MAX_WAIT)).await;
        wait *= 2;
    }
    call().await.map_err(transport_error)
}

fn transport_error(error: B2ApiError) -> CloudTransportError {
    CloudTransportError::Other(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use uuid::Uuid;

    use super::*;
    use crate::sharing::b2_api::B2AllowedBucket;

    const DAY: i64 = 24 * 60 * 60 * 1000;
    /// The time of B2 in these tests. The clock of the computer is years ahead of it.
    const NOW: i64 = 1_000 * DAY;
    const BLOB: &str = "vault/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa.blob";
    const OTHER_BLOB: &str = "vault/bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb.blob";
    const NEXT_MANIFEST: &str = "manifest/manifest-backup-0123456789abcdef.blob";

    /// A folder on B2 that behaves like the real one, with small pages.
    #[derive(Default)]
    struct MockB2 {
        versions: Mutex<Vec<FileVersion>>,
        /// IDs of the versions that can't be deleted.
        locked: HashSet<String>,
        time_for_a_page: Duration,
        /// Every try to delete a version.
        tries: Mutex<Vec<String>>,
        /// What could be read at some moment, by path and ID.
        ever_readable: Mutex<HashSet<(String, String)>>,
    }

    impl MockB2 {
        /// Adds versions as `(path, days ago, is it a marker)`. Each gets the ID `path@days`.
        fn with(versions: &[(&str, i64, bool)]) -> Self {
            let mock = Self::default();
            for (path, days_ago, hides_file) in versions {
                mock.versions.lock().unwrap().push(FileVersion {
                    path: (*path).to_owned(),
                    id: format!("{path}@{days_ago}"),
                    hides_file: *hides_file,
                    made_at: NOW - days_ago * DAY,
                });
            }
            mock.sort();
            mock
        }

        fn sort(&self) {
            self.versions.lock().unwrap().sort_by(|first, second| {
                (first.path.as_str(), -first.made_at).cmp(&(second.path.as_str(), -second.made_at))
            });
            let readable = self.readable();
            self.ever_readable.lock().unwrap().extend(readable);
        }

        /// The newest version of each file that isn't hidden.
        fn readable(&self) -> Vec<(String, String)> {
            let mut seen = HashSet::new();
            let versions = self.versions.lock().unwrap();
            versions
                .iter()
                .filter(|version| seen.insert(version.path.clone()) && !version.hides_file)
                .map(|version| (version.path.clone(), version.id.clone()))
                .collect()
        }

        fn left(&self) -> Vec<String> {
            let versions = self.versions.lock().unwrap();
            versions.iter().map(|version| version.id.clone()).collect()
        }
    }

    #[async_trait]
    impl VersionedFolder for MockB2 {
        async fn list_versions(
            &self,
            prefix: &str,
            start: Option<&B2ListPosition>,
        ) -> Result<VersionPage, CloudTransportError> {
            const PAGE: usize = 3;
            if !self.time_for_a_page.is_zero() {
                tokio::time::sleep(self.time_for_a_page).await;
            }
            let versions = self.versions.lock().unwrap();
            let is_before = |version: &&FileVersion| match start {
                Some(B2ListPosition {
                    file_id: Some(id), ..
                }) => version.id != *id,
                Some(start) => version.path < start.file_name,
                None => false,
            };
            let mut found = versions
                .iter()
                .filter(|version| version.path.starts_with(prefix))
                .skip_while(is_before);
            let page = found.by_ref().take(PAGE).cloned().collect();
            Ok(VersionPage {
                versions: page,
                next: found.next().map(|version| B2ListPosition {
                    file_name: version.path.clone(),
                    file_id: Some(version.id.clone()),
                }),
            })
        }

        async fn delete_version(&self, version: &FileVersion) -> Result<(), CloudTransportError> {
            self.tries.lock().unwrap().push(version.id.clone());
            if self.locked.contains(&version.id) {
                return Err(CloudTransportError::Other("locked".to_owned()));
            }
            self.versions
                .lock()
                .unwrap()
                .retain(|other| other.id != version.id);
            self.sort();
            Ok(())
        }
    }

    /// Empties the whole trash. Returns where to go on, which is `None` with this much time.
    async fn empty(b2: &MockB2) -> Option<String> {
        empty_trash(b2, None, Duration::from_secs(60))
            .await
            .unwrap()
    }

    /// The list that every sync sends just before.
    const NEW_LIST: (&str, i64, bool) = (MANIFEST_BACKUP_BLOB_NAME, 0, false);

    #[tokio::test]
    async fn test_blobs_go_30_days_after_they_were_deleted() {
        let b2 = MockB2::with(&[
            NEW_LIST,
            (BLOB, 90, false),
            (BLOB, 31, true),
            (OTHER_BLOB, 90, false),
            (OTHER_BLOB, 29, true),
        ]);

        assert_eq!(empty(&b2).await, None);

        assert_eq!(
            b2.left(),
            [
                format!("{MANIFEST_BACKUP_BLOB_NAME}@0"),
                format!("{OTHER_BLOB}@29"),
                format!("{OTHER_BLOB}@90"),
            ]
        );
    }

    #[tokio::test]
    async fn test_a_blob_that_was_uploaded_again_stays() {
        let b2 = MockB2::with(&[
            NEW_LIST,
            (BLOB, 90, false),
            (BLOB, 60, true),
            (BLOB, 50, false),
            (OTHER_BLOB, 400, false),
        ]);

        assert_eq!(empty(&b2).await, None);

        assert_eq!(
            b2.left(),
            [
                format!("{MANIFEST_BACKUP_BLOB_NAME}@0"),
                format!("{BLOB}@50"),
                format!("{OTHER_BLOB}@400"),
            ]
        );
    }

    /// Someone who knows the old password must not find anything that it opens.
    #[tokio::test]
    async fn test_replaced_headers_and_lists_go_at_once() {
        let b2 = MockB2::with(&[
            (VAULT_HEADER_BLOB_NAME, 9, false),
            (VAULT_HEADER_BLOB_NAME, 0, false),
            (MANIFEST_BACKUP_BLOB_NAME, 3, false),
            (MANIFEST_BACKUP_BLOB_NAME, 2, false),
            (MANIFEST_BACKUP_BLOB_NAME, 1, false),
            NEW_LIST,
            (NEXT_MANIFEST, 1, false),
            (NEXT_MANIFEST, 0, true),
        ]);

        remove_old_lists(&b2).await.unwrap();

        assert_eq!(
            b2.left(),
            [
                format!("{MANIFEST_BACKUP_BLOB_NAME}@0"),
                format!("{VAULT_HEADER_BLOB_NAME}@0"),
            ]
        );
    }

    /// The first time, there can be more old versions than fit in the time limit.
    #[tokio::test]
    async fn test_what_was_replaced_last_goes_first() {
        let mut versions = vec![(VAULT_HEADER_BLOB_NAME, 0, false), NEW_LIST];
        for days_ago in 1..100 {
            versions.push((VAULT_HEADER_BLOB_NAME, days_ago, false));
            versions.push((MANIFEST_BACKUP_BLOB_NAME, days_ago, false));
        }
        let b2 = MockB2::with(&versions);

        remove_old_lists(&b2).await.unwrap();

        let tries = b2.tries.lock().unwrap();
        // The headers come before the lists: without the salt in its header, no password opens a list.
        assert_eq!(tries[0], format!("{VAULT_HEADER_BLOB_NAME}@1"));
        assert_eq!(tries[1], format!("{VAULT_HEADER_BLOB_NAME}@99"));
        assert_eq!(tries[99], format!("{MANIFEST_BACKUP_BLOB_NAME}@1"));
    }

    #[tokio::test]
    async fn test_files_that_the_app_did_not_make_stay() {
        let users_files = [
            "holiday.jpg",
            "manifest/manifest-backup-old.blob",
            "manifest/notes.txt",
            "shared/holiday/photo.jpg",
            "shared/cccccccccccc4ccc8ccccccccccccccc/photo.jpg",
            "vault-header.json.old",
            "vault/holiday.blob",
            "vault/holiday/photo.jpg",
        ];
        let mut versions = vec![NEW_LIST];
        for file in users_files {
            versions.extend([(file, 400, false), (file, 300, false), (file, 200, true)]);
        }
        let b2 = MockB2::with(&versions);
        let before = b2.left();

        remove_old_lists(&b2).await.unwrap();
        assert_eq!(empty(&b2).await, None);

        assert_eq!(b2.left(), before);
        assert!(b2.tries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_files_of_a_revoked_share_go_after_30_days() {
        let revoked = "shared/cccccccc-cccc-4ccc-8ccc-cccccccccccc/receipts/receipt.blob";
        let b2 = MockB2::with(&[NEW_LIST, (revoked, 90, false), (revoked, 40, true)]);

        assert_eq!(empty(&b2).await, None);

        assert_eq!(b2.left(), [format!("{MANIFEST_BACKUP_BLOB_NAME}@0")]);
    }

    /// If the marker went before what it hides, the deleted file could be read again for a moment, or
    /// forever if the app stops there.
    #[tokio::test]
    async fn test_a_deleted_file_can_never_be_read_again() {
        let mut b2 = MockB2::with(&[
            NEW_LIST,
            (BLOB, 90, false),
            (BLOB, 80, false),
            (BLOB, 31, true),
        ]);
        b2.locked.insert(format!("{BLOB}@80"));

        assert_eq!(empty(&b2).await, None);
        let left = b2.left();
        assert!(!left.contains(&format!("{BLOB}@90")));
        assert!(left.contains(&format!("{BLOB}@31")), "the marker must stay");

        b2.locked.clear();
        assert_eq!(empty(&b2).await, None);

        assert_eq!(b2.left(), [format!("{MANIFEST_BACKUP_BLOB_NAME}@0")]);
        let ever_readable = b2.ever_readable.lock().unwrap();
        assert!(ever_readable.iter().all(|(path, _)| path != BLOB));
    }

    #[tokio::test]
    async fn test_a_version_that_cannot_be_deleted_does_not_stop_the_others() {
        let mut b2 = MockB2::with(&[
            NEW_LIST,
            (BLOB, 90, false),
            (BLOB, 31, true),
            (OTHER_BLOB, 90, false),
            (OTHER_BLOB, 31, true),
        ]);
        b2.locked.insert(format!("{BLOB}@90"));

        assert_eq!(empty(&b2).await, None);

        assert!(!b2.left().iter().any(|id| id.starts_with(OTHER_BLOB)));
    }

    /// Blobs that are still locked come first in the folder every day, and must not stop the others.
    #[tokio::test]
    async fn test_locked_blobs_do_not_stop_the_others() {
        let mut blobs: Vec<String> = (0..200)
            .map(|_| format!("vault/{}.blob", Uuid::new_v4()))
            .collect();
        blobs.sort();
        let mut versions = vec![NEW_LIST];
        for blob in &blobs {
            versions.extend([(blob.as_str(), 90, false), (blob.as_str(), 31, true)]);
        }
        let mut b2 = MockB2::with(&versions);
        let (locked, free) = blobs.split_at(150);
        b2.locked = locked.iter().map(|blob| format!("{blob}@90")).collect();

        assert_eq!(empty(&b2).await, None, "it is done for today");

        let left = b2.left();
        assert!(
            !left
                .iter()
                .any(|id| free.iter().any(|blob| id.starts_with(blob)))
        );
        assert_eq!(left.len(), 1 + 2 * locked.len());
    }

    /// A huge vault, or a slow connection, needs more than one sync. Nearly all blobs are still in use, so
    /// each sync must go on where the last one stopped. Otherwise the last blobs are never reached.
    #[tokio::test(start_paused = true)]
    async fn test_a_trash_that_takes_too_long_is_emptied_in_parts() {
        let shared = "shared/cccccccc-cccc-4ccc-8ccc-cccccccccccc/receipts/receipt.blob";
        let mut blobs: Vec<String> = (0..30)
            .map(|_| format!("vault/{}.blob", Uuid::new_v4()))
            .collect();
        blobs.sort();
        let last_blob = blobs.last().unwrap().as_str();
        let mut versions = vec![NEW_LIST, (shared, 90, false), (shared, 31, true)];
        versions.extend(blobs.iter().map(|blob| (blob.as_str(), 90, false)));
        versions.push((last_blob, 31, true));
        let mut b2 = MockB2::with(&versions);
        b2.time_for_a_page = Duration::from_secs(10);
        let limit = Duration::from_secs(45);

        let mut position = None;
        let mut syncs = 1;
        while let Some(reached) = empty_trash(&b2, position.as_deref(), limit).await.unwrap() {
            assert!(
                position < Some(reached.clone()),
                "sync {syncs} must get further"
            );
            position = Some(reached);
            syncs += 1;
        }

        assert!(syncs > 2, "one sync isn't enough for this test");
        let left = b2.left();
        assert_eq!(
            left.len(),
            1 + 29,
            "the list, and the blobs in use: {left:?}"
        );
        assert!(!left.iter().any(|id| id.starts_with(last_blob)));
    }

    /// A bucket can lock new versions for some time. They must not keep the older ones there, or the header.
    #[tokio::test]
    async fn test_versions_that_are_still_locked_do_not_stop_the_older_ones() {
        let mut versions = vec![(VAULT_HEADER_BLOB_NAME, 0, false)];
        for days_ago in 0..60 {
            versions.push((MANIFEST_BACKUP_BLOB_NAME, days_ago, false));
            versions.push((VAULT_HEADER_BLOB_NAME, days_ago + 1, false));
        }
        let mut b2 = MockB2::with(&versions);
        let is_locked = |id: &String| {
            let (_, days_ago) = id.split_once('@').unwrap();
            days_ago.parse::<i64>().unwrap() < 30
        };
        b2.locked = b2.left().into_iter().filter(is_locked).collect();

        assert!(remove_old_lists(&b2).await.is_err());

        let left = b2.left();
        assert!(left.iter().all(is_locked), "{left:?}");
        assert_eq!(left.len(), 60, "30 lists and 30 headers are locked");
    }

    /// Without a list, nothing tells what time it is for B2. The computer's clock must not be used.
    #[tokio::test]
    async fn test_nothing_goes_too_early_without_the_time_of_b2() {
        let b2 = MockB2::with(&[(BLOB, 90, false), (BLOB, 31, true)]);

        assert_eq!(empty(&b2).await, None);

        assert_eq!(b2.left(), [format!("{BLOB}@31"), format!("{BLOB}@90")]);
    }

    /// B2 brings back the version before the newest one if only that is deleted.
    #[tokio::test]
    async fn test_delete_all_versions_leaves_nothing_to_read() {
        let similar = format!("{NEXT_MANIFEST}.old");
        let b2 = MockB2::with(&[
            (NEXT_MANIFEST, 3, false),
            (NEXT_MANIFEST, 2, true),
            (NEXT_MANIFEST, 1, false),
            (NEXT_MANIFEST, 0, false),
            (&similar, 5, false),
        ]);

        delete_all_versions(&b2, NEXT_MANIFEST).await.unwrap();

        assert_eq!(b2.left(), [format!("{similar}@5")]);
        assert_eq!(
            b2.tries.lock().unwrap().last(),
            Some(&format!("{NEXT_MANIFEST}@0")),
            "the newest version must go last"
        );
    }

    #[tokio::test]
    async fn test_delete_all_versions_of_a_hidden_file_is_not_found() {
        let b2 = MockB2::with(&[(NEXT_MANIFEST, 3, false), (NEXT_MANIFEST, 2, true)]);
        for _ in 0..2 {
            let result = delete_all_versions(&b2, NEXT_MANIFEST).await;
            assert!(matches!(result, Err(CloudTransportError::NotFound)));
            assert!(b2.left().is_empty());
        }
    }

    #[test]
    fn test_the_login_tells_the_bucket_and_whether_it_may_delete() {
        let login = |buckets: &[(&str, Option<&str>)], rights: &[&str]| B2Login {
            auth: B2Auth {
                account_id: String::new(),
                api_url: String::new(),
                download_url: String::new(),
                authorization_token: String::new(),
            },
            buckets: buckets
                .iter()
                .map(|(id, name)| B2AllowedBucket {
                    id: (*id).to_owned(),
                    name: name.map(str::to_owned),
                })
                .collect(),
            capabilities: rights.iter().map(|right| (*right).to_owned()).collect(),
        };
        let two_buckets = [("1", Some("photos")), ("2", Some("vault")), ("3", None)];

        let id = bucket_id_from(&login(&two_buckets, &["listFiles", "deleteFiles"]), "vault");
        assert_eq!(id.unwrap().as_deref(), Some("2"));
        let whole_account = bucket_id_from(&login(&[], &["deleteFiles"]), "vault");
        assert_eq!(whole_account.unwrap(), None);
        assert!(bucket_id_from(&login(&two_buckets, &["writeFiles"]), "vault").is_err());
    }

    /// Starts a server that gives these answers, one for each request. Returns a folder on it, and a task
    /// that ends with the number of requests.
    async fn b2_that_answers(answers: Vec<String>) -> (B2Folder, tokio::task::JoinHandle<usize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = tokio::spawn(async move {
            let mut requests = 0;
            for answer in answers {
                let (mut connection, _) = listener.accept().await.unwrap();
                assert!(connection.read(&mut [0; 4096]).await.unwrap() > 0);
                requests += 1;
                connection.write_all(answer.as_bytes()).await.unwrap();
                connection.shutdown().await.unwrap();
            }
            requests
        });
        let folder = B2Folder {
            client: Client::new(),
            auth: B2Auth {
                account_id: "account".to_owned(),
                download_url: api_url.clone(),
                api_url,
                authorization_token: "token".to_owned(),
            },
            bucket_id: "bucket".to_owned(),
            folder: "folder/".to_owned(),
        };
        (folder, requests)
    }

    fn answer(status: &str, body: &str) -> String {
        let length = body.len();
        format!(
            "HTTP/1.1 {status}\r\nRetry-After: 0\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
        )
    }

    /// A short problem at B2 must not leave an old list there. But a login that may not delete never gets
    /// further by asking again.
    #[tokio::test]
    async fn test_only_temporary_errors_of_b2_are_tried_again() {
        let done = answer("200 OK", "{}");
        let busy = answer("503 Service Unavailable", "");
        let too_many = answer("429 Too Many Requests", "");
        let refused = answer("401 Unauthorized", "");
        let already_gone = answer("400 Bad Request", r#"{"code":"file_not_present"}"#);
        let version = FileVersion {
            path: BLOB.to_owned(),
            id: "id".to_owned(),
            hides_file: false,
            made_at: NOW,
        };
        for (answers, is_deleted) in [
            (vec![busy.clone(), too_many, done], true),
            (vec![busy; MAX_TRIES as usize], false),
            (vec![refused], false),
            (vec![already_gone], true),
        ] {
            let expected_requests = answers.len();
            let (folder, requests) = b2_that_answers(answers).await;

            let result = folder.delete_version(&version).await;

            assert_eq!(result.is_ok(), is_deleted, "{result:?}");
            assert_eq!(requests.await.unwrap(), expected_requests);
        }
    }
}
