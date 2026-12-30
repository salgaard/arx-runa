//! Says when nothing of an open vault is in use any more, also on other threads.

use tokio::sync::watch;

/// Belongs to one open vault. Everything that a lock must wait for has one of its markers: the keys, the database, and
/// whoever works with the vault.
#[derive(Clone, Default)]
pub(crate) struct InUse(watch::Sender<()>);

/// Whoever has this holds back the lock.
#[derive(Debug, Clone)]
pub(crate) struct Marker(#[allow(dead_code, reason = "it only counts")] watch::Receiver<()>);

impl InUse {
    pub(crate) fn marker(&self) -> Marker {
        Marker(self.0.subscribe())
    }

    /// Returns when all markers have been dropped.
    pub(crate) async fn until_unused(&self) {
        self.0.closed().await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_until_unused_waits_for_every_marker_also_for_copies() {
        let in_use = InUse::default();
        in_use.until_unused().await;
        let marker = in_use.marker();
        let copy = marker.clone();
        drop(marker);
        let mut unused = std::pin::pin!(in_use.until_unused());
        let waited = tokio::time::timeout(Duration::from_secs(1), &mut unused).await;
        assert!(waited.is_err());
        drop(copy);
        unused.await;
    }
}
