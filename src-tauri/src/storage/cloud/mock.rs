//! In-memory [`CloudTransport`] mock.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Mutex;

use super::{CloudTransport, CloudTransportError};

/// Plain-data mirror of [`CloudTransportError`] used for failure injection.
#[cfg(any(test, feature = "test-utils"))]
#[derive(Debug, Clone)]
pub enum CloudTransportErrorKind {
    NotFound,
    AuthenticationFailed,
    Timeout,
    IoError {
        kind: std::io::ErrorKind,
        message: String,
    },
    RcloneProcessFailed {
        exit_code: i32,
        stderr_sanitised: String,
    },
    Other(String),
}

/// Path for [`MockCloudTransport::inject_failure`] that lets the removal of old lists fail.
#[cfg(any(test, feature = "test-utils"))]
pub const OLD_LISTS: &str = "old lists";
/// Path for [`MockCloudTransport::inject_failure`] that lets emptying the trash fail.
#[cfg(any(test, feature = "test-utils"))]
pub const TRASH: &str = "trash";
/// Path for [`MockCloudTransport::inject_failure`] that lets a look for files fail.
#[cfg(any(test, feature = "test-utils"))]
pub const LOOKS: &str = "looks";

/// In-memory cloud transport backed by a `HashMap<String, Vec<u8>>`.
#[derive(Debug, Default, Clone)]
pub struct MockCloudTransport {
    blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    trash: Arc<Mutex<BTreeSet<String>>>,
    /// Paths of files that were replaced. Like Backblaze B2, this cloud keeps them.
    old_versions: Arc<Mutex<BTreeSet<String>>>,
    trash_emptied: Arc<AtomicUsize>,
    trash_position: Arc<Mutex<Option<String>>>,
    last_trash_start: Arc<Mutex<Option<Option<String>>>>,
    destination_id: Arc<OnceLock<String>>,
    largest_download: Arc<AtomicUsize>,
    /// Uploads to paths that start with this go into the trash, without an error.
    lost_prefix: Arc<Mutex<Option<String>>>,
    /// How many looks don't show new files yet.
    slow_looks: Arc<AtomicUsize>,
    looks: Arc<AtomicUsize>,
    hides_sizes: Arc<AtomicBool>,
    /// The upload to this path takes a second.
    slow_path: Arc<Mutex<Option<String>>>,
    #[cfg(any(test, feature = "test-utils"))]
    failure_paths: Arc<Mutex<HashMap<String, (CloudTransportErrorKind, usize)>>>,
}

impl MockCloudTransport {
    /// Creates an empty in-memory transport.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the paths of the files in the trash. Those that were deleted for good aren't there.
    pub async fn trash(&self) -> Vec<String> {
        self.trash.lock().await.iter().cloned().collect()
    }

    /// Returns the paths of the files that still have an old version with other contents.
    pub async fn old_versions(&self) -> Vec<String> {
        self.old_versions.lock().await.iter().cloned().collect()
    }

    /// Lets uploads to paths that start with `prefix` go into the trash without an error, as Google Drive
    /// does when rclone still remembers a folder that is there. `None` ends that.
    pub async fn lose_uploads_to(&self, prefix: Option<&str>) {
        *self.lost_prefix.lock().await = prefix.map(str::to_owned);
    }

    /// Lets the next `times` looks show nothing, as a provider that needs a moment to show new files.
    pub fn show_nothing_for(&self, times: usize) {
        self.slow_looks.store(times, Ordering::SeqCst);
    }

    /// Lets looks show no sizes, as some providers do.
    pub fn hide_sizes(&self) {
        self.hides_sizes.store(true, Ordering::SeqCst);
    }

    /// Lets the upload to this path take a second. Others can fail meanwhile.
    pub async fn slow_down_upload_to(&self, path: &str) {
        *self.slow_path.lock().await = Some(path.to_owned());
    }

    /// Returns how often files were looked up.
    pub fn looks(&self) -> usize {
        self.looks.load(Ordering::SeqCst)
    }

    /// Returns how often the trash was emptied.
    pub fn trash_emptied(&self) -> usize {
        self.trash_emptied.load(Ordering::SeqCst)
    }

    /// Returns the size of the largest file that was downloaded.
    pub fn largest_download(&self) -> usize {
        self.largest_download.load(Ordering::SeqCst)
    }

    /// Lets the next time that the trash is emptied stop at `path`.
    pub async fn leave_trash_at(&self, path: &str) {
        *self.trash_position.lock().await = Some(path.to_owned());
    }

    /// Returns where the trash was emptied from the last time. `None` if it never was.
    pub async fn last_trash_start(&self) -> Option<Option<String>> {
        self.last_trash_start.lock().await.clone()
    }

    #[cfg(any(test, feature = "test-utils"))]
    /// Injects a one-shot failure for `path`.
    pub async fn inject_failure(&self, path: &str, kind: CloudTransportErrorKind) {
        self.inject_failures(path, kind, 1).await;
    }

    #[cfg(any(test, feature = "test-utils"))]
    /// Lets the next `times` operations on `path` fail.
    pub async fn inject_failures(&self, path: &str, kind: CloudTransportErrorKind, times: usize) {
        self.failure_paths
            .lock()
            .await
            .insert(path.to_owned(), (kind, times));
    }

    #[cfg(any(test, feature = "test-utils"))]
    /// Lets the next `times` downloads of `path` fail, but not its upload.
    pub async fn inject_download_failures(
        &self,
        path: &str,
        kind: CloudTransportErrorKind,
        times: usize,
    ) {
        self.inject_failures(&download_of(path), kind, times).await;
    }

    #[cfg(any(test, feature = "test-utils"))]
    async fn check_failure(&self, path: &str) -> Result<(), CloudTransportError> {
        let maybe_kind = {
            let mut failure_paths = self.failure_paths.lock().await;
            match failure_paths.remove(path) {
                Some((kind, times)) if times > 1 => {
                    failure_paths.insert(path.to_owned(), (kind.clone(), times - 1));
                    Some(kind)
                }
                last => last.map(|(kind, _)| kind),
            }
        };
        if let Some(kind) = maybe_kind {
            return Err(match kind {
                CloudTransportErrorKind::NotFound => CloudTransportError::NotFound,
                CloudTransportErrorKind::AuthenticationFailed => {
                    CloudTransportError::AuthenticationFailed
                }
                CloudTransportErrorKind::Timeout => CloudTransportError::Timeout,
                CloudTransportErrorKind::IoError { kind, message } => {
                    CloudTransportError::IoError(std::io::Error::new(kind, message))
                }
                CloudTransportErrorKind::RcloneProcessFailed {
                    exit_code,
                    stderr_sanitised,
                } => CloudTransportError::RcloneProcessFailed {
                    exit_code,
                    stderr_sanitised,
                },
                CloudTransportErrorKind::Other(message) => CloudTransportError::Other(message),
            });
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "test-utils"))]
fn download_of(path: &str) -> String {
    format!("download of {path}")
}

#[async_trait]
impl CloudTransport for MockCloudTransport {
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        #[cfg(any(test, feature = "test-utils"))]
        self.check_failure(remote_path).await?;

        if self.slow_path.lock().await.as_deref() == Some(remote_path) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let bytes = tokio::fs::read(local_path).await?;
        let lost_prefix = self.lost_prefix.lock().await.clone();
        if lost_prefix.is_some_and(|prefix| remote_path.starts_with(&prefix)) {
            self.trash.lock().await.insert(remote_path.to_owned());
            return Ok(());
        }
        let replaced = self
            .blobs
            .lock()
            .await
            .insert(remote_path.to_owned(), bytes.clone());
        if replaced.is_some_and(|old_bytes| old_bytes != bytes) {
            self.old_versions
                .lock()
                .await
                .insert(remote_path.to_owned());
        }
        Ok(())
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<(), CloudTransportError> {
        #[cfg(any(test, feature = "test-utils"))]
        {
            self.check_failure(remote_path).await?;
            self.check_failure(&download_of(remote_path)).await?;
        }

        let bytes = self
            .blobs
            .lock()
            .await
            .get(remote_path)
            .cloned()
            .ok_or(CloudTransportError::NotFound)?;
        self.largest_download
            .fetch_max(bytes.len(), Ordering::SeqCst);
        tokio::fs::write(local_path, bytes).await?;
        Ok(())
    }

    async fn download_blob_up_to(
        &self,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        let size = self.blobs.lock().await.get(remote_path).map(Vec::len);
        match size {
            Some(0) => Err(CloudTransportError::NotFound),
            Some(size) if size as u64 > largest_size => Err(CloudTransportError::TooLarge),
            _ => self.download_blob(remote_path, local_path).await,
        }
    }

    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        #[cfg(any(test, feature = "test-utils"))]
        self.check_failure(remote_path).await?;

        self.blobs.lock().await.remove(remote_path);
        self.old_versions.lock().await.remove(remote_path);
        Ok(())
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        #[cfg(any(test, feature = "test-utils"))]
        self.check_failure(remote_path).await?;

        if self.blobs.lock().await.remove(remote_path).is_some() {
            self.trash.lock().await.insert(remote_path.to_owned());
        }
        Ok(())
    }

    async fn remove_old_lists(&self) -> Result<(), CloudTransportError> {
        #[cfg(any(test, feature = "test-utils"))]
        self.check_failure(OLD_LISTS).await?;

        let is_blob = |path: &String| path.starts_with("vault/") || path.starts_with("shared/");
        self.old_versions.lock().await.retain(is_blob);
        Ok(())
    }

    async fn empty_trash(
        &self,
        start: Option<&str>,
    ) -> Result<Option<String>, CloudTransportError> {
        #[cfg(any(test, feature = "test-utils"))]
        self.check_failure(TRASH).await?;

        self.trash_emptied.fetch_add(1, Ordering::SeqCst);
        *self.last_trash_start.lock().await = Some(start.map(str::to_owned));
        Ok(self.trash_position.lock().await.take())
    }

    async fn look_up(
        &self,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        self.looks.fetch_add(1, Ordering::SeqCst);
        #[cfg(any(test, feature = "test-utils"))]
        self.check_failure(LOOKS).await?;
        let one_less = |times: usize| times.checked_sub(1);
        let shows_nothing =
            self.slow_looks
                .try_update(Ordering::SeqCst, Ordering::SeqCst, one_less);
        if shows_nothing.is_ok() {
            return Ok(HashMap::new());
        }
        let blobs = self.blobs.lock().await;
        let found = remote_paths.iter().filter_map(|path| {
            let size = blobs.get(path)?.len() as u64;
            let is_known = !self.hides_sizes.load(Ordering::SeqCst);
            Some((path.clone(), is_known.then_some(size)))
        });
        Ok(found.collect())
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        #[cfg(any(test, feature = "test-utils"))]
        self.check_failure(remote_prefix).await?;

        let mut matches: Vec<String> = self
            .blobs
            .lock()
            .await
            .keys()
            .filter(|key| key.starts_with(remote_prefix) && key.len() > remote_prefix.len())
            .cloned()
            .collect();
        matches.sort_unstable();
        Ok(matches)
    }

    /// A share of this cloud can only be fetched through a clone of it, because it has no real login.
    async fn generate_share_credentials(
        &self,
        path_prefix: &str,
        _ttl_seconds: u32,
    ) -> Result<Option<serde_json::Value>, CloudTransportError> {
        Ok(Some(serde_json::json!({
            "provider": "mock",
            "path_prefix": path_prefix,
        })))
    }

    /// Each cloud has its own, and its clones have the same one.
    fn destination_id(&self) -> Option<&str> {
        let new_id = || uuid::Uuid::new_v4().to_string();
        Some(self.destination_id.get_or_init(new_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_mock_upload_download_round_trip_preserves_bytes() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let source_path = directory.path().join("source.bin");
        let download_path = directory.path().join("download.bin");
        let payload = b"vault header bytes".to_vec();
        tokio::fs::write(&source_path, &payload).await.unwrap();

        transport
            .upload_blob(&source_path, "vault/vault-header.json")
            .await
            .unwrap();
        transport
            .download_blob("vault/vault-header.json", &download_path)
            .await
            .unwrap();

        let recovered = tokio::fs::read(&download_path).await.unwrap();
        assert_eq!(recovered, payload);
    }

    #[tokio::test]
    async fn test_mock_download_missing_path_returns_not_found() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let download_path = directory.path().join("missing.bin");

        let result = transport
            .download_blob("missing.json", &download_path)
            .await;

        assert!(matches!(result, Err(CloudTransportError::NotFound)));
    }

    #[tokio::test]
    async fn test_mock_upload_overwrites_existing_blob_idempotently() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let first_path = directory.path().join("first.bin");
        let second_path = directory.path().join("second.bin");
        let download_path = directory.path().join("download.bin");
        tokio::fs::write(&first_path, b"first").await.unwrap();
        tokio::fs::write(&second_path, b"second").await.unwrap();

        transport
            .upload_blob(&first_path, "vault.json")
            .await
            .unwrap();
        transport
            .upload_blob(&second_path, "vault.json")
            .await
            .unwrap();
        transport
            .download_blob("vault.json", &download_path)
            .await
            .unwrap();

        let recovered = tokio::fs::read(download_path).await.unwrap();
        assert_eq!(recovered, b"second");
    }

    #[tokio::test]
    async fn test_mock_delete_removes_blob() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let source_path = directory.path().join("source.bin");
        let download_path = directory.path().join("download.bin");
        tokio::fs::write(&source_path, b"x").await.unwrap();

        transport
            .upload_blob(&source_path, "vault/a.blob")
            .await
            .unwrap();
        transport.delete_for_good("vault/a.blob").await.unwrap();

        let result = transport
            .download_blob("vault/a.blob", &download_path)
            .await;
        assert!(matches!(result, Err(CloudTransportError::NotFound)));
    }

    #[tokio::test]
    async fn test_mock_delete_nonexistent_path_is_idempotent() {
        let transport = MockCloudTransport::new();

        let result = transport.delete_for_good("missing").await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_mock_list_blobs_filters_by_prefix() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let payload_path = directory.path().join("payload.bin");
        tokio::fs::write(&payload_path, b"x").await.unwrap();

        transport
            .upload_blob(&payload_path, "vault/a.blob")
            .await
            .unwrap();
        transport
            .upload_blob(&payload_path, "vault/b.blob")
            .await
            .unwrap();
        transport
            .upload_blob(&payload_path, "manifest/x.blob")
            .await
            .unwrap();

        let blobs = transport.list_blobs("vault/").await.unwrap();
        assert_eq!(blobs, vec!["vault/a.blob", "vault/b.blob"]);
    }

    #[tokio::test]
    async fn test_mock_list_blobs_empty_prefix_returns_all_paths() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let payload_path = directory.path().join("payload.bin");
        tokio::fs::write(&payload_path, b"x").await.unwrap();

        transport
            .upload_blob(&payload_path, "b/path")
            .await
            .unwrap();
        transport
            .upload_blob(&payload_path, "a/path")
            .await
            .unwrap();

        let blobs = transport.list_blobs("").await.unwrap();
        assert_eq!(blobs, vec!["a/path", "b/path"]);
    }

    #[tokio::test]
    async fn test_mock_list_blobs_prefix_results_are_stable_and_exclude_exact_prefix_path() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let payload_path = directory.path().join("payload.bin");
        tokio::fs::write(&payload_path, b"x").await.unwrap();

        transport
            .upload_blob(&payload_path, "vault/")
            .await
            .unwrap();
        transport
            .upload_blob(&payload_path, "vault/z.blob")
            .await
            .unwrap();
        transport
            .upload_blob(&payload_path, "vault/a.blob")
            .await
            .unwrap();

        let first = transport.list_blobs("vault/").await.unwrap();
        let second = transport.list_blobs("vault/").await.unwrap();

        assert_eq!(first, vec!["vault/a.blob", "vault/z.blob"]);
        assert_eq!(second, first);
    }

    #[tokio::test]
    async fn test_mock_inject_authentication_failure_variant() {
        let transport = MockCloudTransport::new();
        transport
            .inject_failure("vault/auth", CloudTransportErrorKind::AuthenticationFailed)
            .await;
        let directory = tempdir().unwrap();
        let source_path = directory.path().join("source.bin");
        tokio::fs::write(&source_path, b"x").await.unwrap();

        let result = transport.upload_blob(&source_path, "vault/auth").await;
        assert!(matches!(
            result,
            Err(CloudTransportError::AuthenticationFailed)
        ));
    }

    #[tokio::test]
    async fn test_mock_inject_timeout_variant_on_upload() {
        let transport = MockCloudTransport::new();
        transport
            .inject_failure("vault/timeout", CloudTransportErrorKind::Timeout)
            .await;
        let directory = tempdir().unwrap();
        let source_path = directory.path().join("source.bin");
        tokio::fs::write(&source_path, b"x").await.unwrap();

        let result = transport.upload_blob(&source_path, "vault/timeout").await;
        assert!(matches!(result, Err(CloudTransportError::Timeout)));
    }

    #[tokio::test]
    async fn test_mock_inject_not_found_variant_on_download_is_one_shot() {
        let transport = MockCloudTransport::new();
        let directory = tempdir().unwrap();
        let source_path = directory.path().join("source.bin");
        let download_path = directory.path().join("download.bin");
        tokio::fs::write(&source_path, b"present").await.unwrap();
        transport
            .upload_blob(&source_path, "vault/not-found")
            .await
            .unwrap();
        transport
            .inject_failure("vault/not-found", CloudTransportErrorKind::NotFound)
            .await;

        let first = transport
            .download_blob("vault/not-found", &download_path)
            .await;
        assert!(matches!(first, Err(CloudTransportError::NotFound)));

        transport
            .download_blob("vault/not-found", &download_path)
            .await
            .unwrap();
        let recovered = tokio::fs::read(download_path).await.unwrap();
        assert_eq!(recovered, b"present");
    }

    #[tokio::test]
    async fn test_mock_inject_io_error_variant_on_delete_preserves_kind_and_message() {
        let transport = MockCloudTransport::new();
        transport
            .inject_failure(
                "vault/io",
                CloudTransportErrorKind::IoError {
                    kind: std::io::ErrorKind::PermissionDenied,
                    message: "permission denied".to_string(),
                },
            )
            .await;

        let result = transport.delete_for_good("vault/io").await;
        match result {
            Err(CloudTransportError::IoError(error)) => {
                assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
                assert_eq!(error.to_string(), "permission denied");
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_mock_inject_rclone_process_failed_variant_carries_exit_code_and_stderr() {
        let transport = MockCloudTransport::new();
        transport
            .inject_failure(
                "vault/rclone",
                CloudTransportErrorKind::RcloneProcessFailed {
                    exit_code: 12,
                    stderr_sanitised: "sanitised".to_string(),
                },
            )
            .await;
        let directory = tempdir().unwrap();
        let download_path = directory.path().join("download.bin");

        let result = transport
            .download_blob("vault/rclone", &download_path)
            .await;
        match result {
            Err(CloudTransportError::RcloneProcessFailed {
                exit_code,
                stderr_sanitised,
            }) => {
                assert_eq!(exit_code, 12);
                assert_eq!(stderr_sanitised, "sanitised");
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_mock_inject_other_variant_on_delete() {
        let transport = MockCloudTransport::new();
        transport
            .inject_failure(
                "vault/other",
                CloudTransportErrorKind::Other("forced-other".to_string()),
            )
            .await;

        let result = transport.delete_for_good("vault/other").await;
        assert!(matches!(
            result,
            Err(CloudTransportError::Other(message)) if message == "forced-other"
        ));
    }

    #[tokio::test]
    async fn test_mock_upload_bubbles_io_error_when_local_path_unreadable() {
        let transport = MockCloudTransport::new();
        let missing_path = tempdir().unwrap().path().join("missing/source.bin");

        let result = transport.upload_blob(&missing_path, "vault/io").await;
        assert!(matches!(result, Err(CloudTransportError::IoError(_))));
    }
}
