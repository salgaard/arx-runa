//! Uploads that only count when the storage shows them.
//!
//! An upload without an error isn't enough. If the vault's folder was put in the trash meanwhile, rclone can
//! go on uploading there, and nobody else sees the files. When the provider empties the trash, they are gone.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::manifest_backup::{
    MANIFEST_BACKUP_DOWNLOAD_STAGING_FILE_NAME, MANIFEST_BACKUP_UPLOAD_STAGING_FILE_NAME,
    MANIFEST_EXPORT_FILE_NAME,
};
use super::sync::{CONFLICT_PROBE_DB_FILE_NAME, checksum_of_file, remove_file_if_present};
use super::vault_header_io::VAULT_HEADER_UPLOAD_STAGING_FILE_NAME;
use super::{CloudTransport, CloudTransportError};

/// How long to wait before looking again. Some providers need a moment until they show a new file.
const WAITS_BETWEEN_LOOKS: [Duration; 3] = if cfg!(test) {
    [Duration::ZERO; 3]
} else {
    [
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
    ]
};

/// What a look has found: the files that are there, with their sizes, as [`CloudTransport::look_up`] returns
/// them.
type LookResult = HashMap<String, Option<u64>>;

/// A blob that waits on this computer until a sync is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WaitingBlob {
    pub(super) local_path: PathBuf,
    pub(super) remote_path: String,
    pub(super) size: u64,
}

/// Uploads a list of files or a header, and returns when the storage has it.
///
/// Such a file usually replaces an older one of the same size. So it is read back, and its contents must be
/// the same.
///
/// # Errors
/// [`CloudTransportError::UploadMissing`] if the storage has no such file after some seconds, or another one.
pub(super) async fn upload_and_read_back(
    cloud_transport: &dyn CloudTransport,
    local_path: &Path,
    remote_path: &str,
) -> Result<(), CloudTransportError> {
    cloud_transport.upload_blob(local_path, remote_path).await?;

    let read_back_path = read_back_path(local_path);
    let mut waits = WAITS_BETWEEN_LOOKS.into_iter();
    let result = loop {
        // Also looks again after an error: it says nothing about the file, which has usually arrived. But not after a
        // timeout, which takes minutes, and somebody waits for this: a lock, a password change or a new vault.
        let problem = match has_same_contents(
            cloud_transport,
            local_path,
            remote_path,
            &read_back_path,
        )
        .await
        {
            Ok(true) => break Ok(()),
            Ok(false) => CloudTransportError::UploadMissing,
            Err(error @ (CloudTransportError::Timeout | CloudTransportError::ConnectionClosed)) => {
                break Err(error);
            }
            Err(error) => error,
        };
        tracing::warn!(remote_path, error = %problem, "could not read back what was just uploaded");
        let Some(wait) = waits.next() else {
            break Err(problem);
        };
        tokio::time::sleep(wait).await;
    };
    remove_read_back(&read_back_path).await;
    result
}

fn read_back_path(local_path: &Path) -> PathBuf {
    local_path.with_extension("read-back")
}

/// Removes the copy that was read back.
async fn remove_read_back(read_back_path: &Path) {
    if let Err(error) = remove_file_if_present(read_back_path).await {
        tracing::warn!(%error, "could not remove what was read back");
    }
}

/// Removes the lists of files and the headers that a sync, a backup or a key change has left in its folder,
/// because a lock or the end of the app has stopped it. Nothing of that may still be running.
///
/// A password change doesn't reach them, so the old password would still open them.
pub(crate) async fn discard_lists_of_stopped_work(staging_dir: &Path) {
    let names = [
        MANIFEST_BACKUP_UPLOAD_STAGING_FILE_NAME,
        VAULT_HEADER_UPLOAD_STAGING_FILE_NAME,
        MANIFEST_BACKUP_DOWNLOAD_STAGING_FILE_NAME,
        MANIFEST_EXPORT_FILE_NAME,
        CONFLICT_PROBE_DB_FILE_NAME,
    ];
    let removal = async {
        let mut entries = tokio::fs::read_dir(staging_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Also the copy that was read back, a part of a download, and what SQLite leaves next to a database.
            let is_left = names.iter().any(|left| {
                let stem = left.split('.').next().unwrap_or(left);
                name.strip_prefix(stem)
                    .is_some_and(|rest| rest.starts_with('.'))
            });
            if is_left && let Err(error) = remove_file_if_present(&entry.path()).await {
                // The others must still go.
                tracing::warn!(%error, "could not remove a list that stopped work has left");
            }
        }
        Ok::<(), std::io::Error>(())
    };
    match removal.await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!(%error, "could not remove what stopped work has left");
        }
        _ => {}
    }
}

/// Downloads a file to `read_back_path`, and compares it with the one on this computer.
async fn has_same_contents(
    cloud_transport: &dyn CloudTransport,
    local_path: &Path,
    remote_path: &str,
    read_back_path: &Path,
) -> Result<bool, CloudTransportError> {
    let sent_bytes = tokio::fs::metadata(local_path).await?.len();
    let downloaded = cloud_transport
        .download_blob(remote_path, read_back_path, sent_bytes)
        .await;
    match downloaded {
        Err(CloudTransportError::NotFound | CloudTransportError::TooLarge) => return Ok(false),
        result => result?,
    }
    Ok(checksum_of_file(read_back_path).await? == checksum_of_file(local_path).await?)
}

/// Looks for files until `is_enough`, or until some seconds have passed. Then it returns the last result.
///
/// Also looks again after an error, so that a short network problem doesn't end a sync of many hours.
async fn look_until(
    cloud_transport: &dyn CloudTransport,
    remote_paths: &[String],
    is_enough: &(dyn Fn(&LookResult) -> bool + Send + Sync),
) -> Result<LookResult, CloudTransportError> {
    let mut waits = WAITS_BETWEEN_LOOKS.into_iter();
    loop {
        let result = cloud_transport.look_up(remote_paths).await;
        match &result {
            Ok(found) if is_enough(found) => return result,
            Ok(_) => tracing::warn!("the storage doesn't show all files yet"),
            Err(error) => tracing::warn!(%error, "could not look for files"),
        }
        let Some(wait) = waits.next() else {
            return result;
        };
        tokio::time::sleep(wait).await;
    }
}

/// Returns whether the storage shows a blob that this sync has sent. If the provider can't tell sizes, the
/// name must do.
///
/// Only for blobs: each has a name of its own and never changes, so the size tells if it is whole.
fn is_shown(found: &LookResult, blob: &WaitingBlob) -> bool {
    match found.get(&blob.remote_path) {
        Some(Some(size)) => *size == blob.size,
        Some(None) => true,
        None => false,
    }
}

fn paths_of(blobs: &[WaitingBlob]) -> Vec<String> {
    blobs.iter().map(|blob| blob.remote_path.clone()).collect()
}

/// Returns the blobs that must be sent. The others are there already, from a sync that was stopped.
///
/// One without a known size is sent again, because it can be only a part.
pub(super) async fn find_unsent<'a>(
    cloud_transport: &dyn CloudTransport,
    blobs: &'a [WaitingBlob],
) -> Result<Vec<&'a WaitingBlob>, CloudTransportError> {
    let found = look_until(cloud_transport, &paths_of(blobs), &|_| true).await?;
    let is_whole = |blob: &WaitingBlob| found.get(&blob.remote_path) == Some(&Some(blob.size));
    Ok(blobs.iter().filter(|blob| !is_whole(blob)).collect())
}

/// Returns when the storage shows all these blobs, which were just sent.
///
/// # Errors
/// [`CloudTransportError::UploadMissing`] if it doesn't, after some seconds.
pub(super) async fn confirm(
    cloud_transport: &dyn CloudTransport,
    blobs: &[WaitingBlob],
) -> Result<(), CloudTransportError> {
    let has_all = |found: &LookResult| blobs.iter().all(|blob| is_shown(found, blob));
    let found = look_until(cloud_transport, &paths_of(blobs), &has_all).await?;
    if has_all(&found) {
        Ok(())
    } else {
        Err(CloudTransportError::UploadMissing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, LOOKS, MockCloudTransport};

    async fn upload_text(cloud: &MockCloudTransport, remote_path: &str, text: &str) {
        let directory = tempfile::tempdir().unwrap();
        let local_path = directory.path().join("file");
        std::fs::write(&local_path, text).unwrap();
        cloud.upload_blob(&local_path, remote_path).await.unwrap();
    }

    fn blob(remote_path: &str, size: u64) -> WaitingBlob {
        WaitingBlob {
            local_path: PathBuf::new(),
            remote_path: remote_path.to_owned(),
            size,
        }
    }

    /// Verifies that a part of a blob is sent again, also if the provider can't tell its size.
    #[tokio::test]
    async fn test_find_unsent_returns_all_that_are_not_surely_whole() {
        let cloud = MockCloudTransport::new();
        upload_text(&cloud, "whole", "whole").await;
        upload_text(&cloud, "part", "pa").await;
        let blobs = [blob("whole", 5), blob("part", 4), blob("absent", 6)];

        let unsent = find_unsent(&cloud, &blobs).await.unwrap();
        assert_eq!(unsent, [&blobs[1], &blobs[2]]);

        cloud.hide_sizes();
        assert_eq!(find_unsent(&cloud, &blobs).await.unwrap().len(), 3);
        // This sync has sent them, so they are whole.
        confirm(&cloud, &blobs[..2]).await.unwrap();
    }

    #[tokio::test]
    async fn test_confirm_looks_again_until_everything_is_there() {
        let blobs = [blob("first", 4), blob("second", 4)];
        for (slow_looks, is_confirmed, expected_looks) in
            [(0, true, 1), (2, true, 3), (9, false, 4)]
        {
            let cloud = MockCloudTransport::new();
            upload_text(&cloud, "first", "text").await;
            upload_text(&cloud, "second", "text").await;
            cloud.show_nothing_for(slow_looks);

            let result = confirm(&cloud, &blobs).await;

            assert_eq!(result.is_ok(), is_confirmed, "{result:?}");
            assert_eq!(cloud.looks(), expected_looks);
        }
    }

    /// Verifies that a short network problem doesn't fail what has arrived, but a long one does.
    #[tokio::test]
    async fn test_looks_go_on_after_an_error() {
        for (failures, is_confirmed) in [(2, true), (9, false)] {
            let cloud = MockCloudTransport::new();
            upload_text(&cloud, "blob", "text").await;
            let blobs = [blob("blob", 4)];
            let fail =
                |path| cloud.inject_failures(path, CloudTransportErrorKind::Timeout, failures);

            fail(LOOKS).await;
            let result = confirm(&cloud, &blobs).await;
            assert_eq!(result.is_ok(), is_confirmed, "{result:?}");
            fail(LOOKS).await;
            let result = find_unsent(&cloud, &blobs).await;
            assert_eq!(result.is_ok(), is_confirmed, "{result:?}");

            let directory = tempfile::tempdir().unwrap();
            let local_path = directory.path().join("list");
            std::fs::write(&local_path, "text").unwrap();
            cloud
                .inject_download_failures(
                    "list",
                    CloudTransportErrorKind::Other(String::new()),
                    failures,
                )
                .await;
            let result = upload_and_read_back(&cloud, &local_path, "list").await;
            assert_eq!(result.is_ok(), is_confirmed, "{result:?}");
        }
    }

    #[tokio::test]
    async fn test_upload_and_read_back_stops_after_a_timeout() {
        let cloud = MockCloudTransport::new();
        let directory = tempfile::tempdir().unwrap();
        let local_path = directory.path().join("list");
        std::fs::write(&local_path, "text").unwrap();
        cloud
            .inject_download_failures("list", CloudTransportErrorKind::Timeout, 1)
            .await;

        let result = upload_and_read_back(&cloud, &local_path, "list").await;

        assert!(
            matches!(result, Err(CloudTransportError::Timeout)),
            "{result:?}"
        );
    }

    /// Verifies that an older list of the same size isn't taken for the new one.
    #[tokio::test]
    async fn test_upload_and_read_back_fails_while_the_storage_has_another_file() {
        let cloud = MockCloudTransport::new();
        let directory = tempfile::tempdir().unwrap();
        let local_path = directory.path().join("list.blob");
        std::fs::write(&local_path, "old").unwrap();
        upload_and_read_back(&cloud, &local_path, "list")
            .await
            .unwrap();
        std::fs::write(&local_path, "new").unwrap();

        for lost_prefix in [Some("list"), None] {
            cloud.lose_uploads_to(lost_prefix).await;
            let result = upload_and_read_back(&cloud, &local_path, "list").await;
            assert_eq!(
                matches!(result, Err(CloudTransportError::UploadMissing)),
                lost_prefix.is_some(),
                "{result:?}"
            );
            assert_eq!(result.is_ok(), lost_prefix.is_none());
        }
        let left: Vec<_> = std::fs::read_dir(directory.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "only the list itself may be left: {left:?}");
    }
}
