//! Deletes many files of a storage.

use futures_util::stream::{BoxStream, StreamExt};
use rand::seq::SliceRandom;

use super::{CloudTransport, CloudTransportError};

/// How many files are deleted at the same time. That makes it fast: each one waits for the cloud most of the time.
const CONCURRENT_DELETIONS: usize = 8;
/// After so many failures in a row, the storage can't be reached or refuses everything. Trying the others too could
/// take hours.
const MOST_FAILURES_IN_A_ROW: usize = 32;

/// Moves files to the trash, several at the same time. Dropping it stops the rest.
pub(crate) struct Deletions<'a> {
    results: BoxStream<'a, (String, Result<(), CloudTransportError>)>,
    failures_in_a_row: usize,
}

impl<'a> Deletions<'a> {
    /// Starts with the first call of [`Self::next_deleted`]. The order is random, so that some files that can never be
    /// deleted don't stop it at the same place each time.
    pub(crate) fn new(cloud_transport: &'a dyn CloudTransport, mut paths: Vec<String>) -> Self {
        paths.shuffle(&mut rand::rng());
        let deletions = paths.into_iter().map(move |path| async move {
            let result = cloud_transport.move_to_trash(&path).await;
            (path, result)
        });
        Self {
            results: futures_util::stream::iter(deletions)
                .buffer_unordered(CONCURRENT_DELETIONS)
                .boxed(),
            failures_in_a_row: 0,
        }
    }

    /// Returns the path of the next file that is deleted, or `None` at the end. One that wasn't there counts too.
    ///
    /// Each file is only tried once here, because the connection already tries again. A failure is only logged. So
    /// whoever calls this must keep the paths that it never returns.
    pub(crate) async fn next_deleted(&mut self) -> Option<String> {
        while self.failures_in_a_row < MOST_FAILURES_IN_A_ROW {
            match self.results.next().await? {
                (path, Ok(()) | Err(CloudTransportError::NotFound)) => {
                    self.failures_in_a_row = 0;
                    return Some(path);
                }
                (path, Err(error)) => {
                    self.failures_in_a_row += 1;
                    tracing::warn!(remote_path = %path, %error, "could not delete a file");
                }
            }
        }
        tracing::warn!("deleting has stopped, because it only fails");
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::*;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};

    async fn cloud_with(count: usize) -> (MockCloudTransport, Vec<String>) {
        let cloud = MockCloudTransport::new();
        let source = tempfile::NamedTempFile::new().unwrap();
        let paths: Vec<_> = (0..count).map(|number| format!("vault/{number}")).collect();
        for path in &paths {
            cloud.upload_blob(source.path(), path).await.unwrap();
        }
        (cloud, paths)
    }

    async fn delete_all(cloud: &MockCloudTransport, paths: Vec<String>) -> Vec<String> {
        let mut deletions = Deletions::new(cloud, paths);
        let mut deleted = Vec::new();
        while let Some(path) = deletions.next_deleted().await {
            deleted.push(path);
        }
        deleted.sort_unstable();
        deleted
    }

    /// One after another, it would take 80 seconds.
    #[tokio::test(start_paused = true)]
    async fn test_files_are_deleted_at_the_same_time_and_failures_are_left_out() {
        let (cloud, mut paths) = cloud_with(80).await;
        cloud.slow_down_deletions();
        let failure = CloudTransportErrorKind::Timeout;
        cloud.inject_failure("vault/7", failure).await;
        let missing = CloudTransportErrorKind::NotFound;
        cloud.inject_failure("vault/8", missing).await;
        let started = Instant::now();

        let deleted = delete_all(&cloud, paths.clone()).await;

        assert!(started.elapsed() <= Duration::from_secs(11));
        paths.retain(|path| path != "vault/7");
        paths.sort_unstable();
        assert_eq!(deleted, paths);
        // Only tried once.
        let left = cloud.list_blobs("").await.unwrap();
        assert_eq!(left, ["vault/7", "vault/8"]);
    }

    #[tokio::test]
    async fn test_storage_that_refuses_everything_is_soon_left_alone() {
        let (cloud, paths) = cloud_with(500).await;
        for path in &paths {
            let failure = CloudTransportErrorKind::AuthenticationFailed;
            cloud.inject_failure(path, failure).await;
        }
        assert!(delete_all(&cloud, paths.clone()).await.is_empty());
        // Whoever wasn't tried still has its failure.
        let deleted = delete_all(&cloud, paths).await;
        assert!(deleted.len() < 100, "{} were tried", deleted.len());
    }
}
