//! When a storage has to remove what it keeps of deleted and replaced files. Only Backblaze B2 needs to be
//! told: it keeps everything forever.
//!
//! Old headers and lists go at every sync, backup and key change, because a replaced password still opens
//! them. Deleted blobs stay for 30 days, as in a trash. That reads the whole folder, so it is done once a
//! day.

use std::time::{SystemTime, UNIX_EPOCH};

use super::CloudTransport;
use crate::storage::error::StorageError;
use crate::storage::metadata_store::MetadataStore;
use crate::storage::sqlcipher::SqlCipherMetadataStore;

const DAY_IN_SECONDS: i64 = 24 * 60 * 60;

/// Removes the headers and lists that were replaced in this storage.
///
/// Call it when the storage has the current header and the list that fits it. A failure is only logged,
/// because the next sync or backup tries again.
pub(crate) async fn remove_old_lists(cloud_transport: &dyn CloudTransport) {
    if let Err(error) = cloud_transport.remove_old_lists().await {
        tracing::warn!(%error, "could not remove all old lists; the next sync tries again");
    }
}

/// Removes the blobs that were deleted 30 days ago, if that wasn't done today. Call it after the list was
/// sent.
///
/// A failure is only logged. Deleted blobs do no harm, they only take up space.
pub(super) async fn empty_trash_once_a_day(
    cloud_transport: &dyn CloudTransport,
    metadata_store: &SqlCipherMetadataStore,
) {
    let result = empty_trash_at(cloud_transport, metadata_store, now_unix_seconds()).await;
    if let Err(error) = result {
        tracing::warn!(%error, "could not note that the trash was emptied");
    }
}

/// `now` is the time on this computer. It only decides when this happens again, and not which blobs go.
async fn empty_trash_at(
    cloud_transport: &dyn CloudTransport,
    metadata_store: &SqlCipherMetadataStore,
    now: i64,
) -> Result<(), StorageError> {
    let Some(destination_id) = cloud_transport.destination_id() else {
        return Ok(());
    };
    // The time when it was emptied, or the path where the next sync goes on.
    let key = format!("trash_emptied:{destination_id}");
    let last_time = metadata_store.get_meta(&key).await?;
    let start = match last_time.as_deref().map(|time| (time, time.parse::<i64>())) {
        // A time in the future is from a clock that was wrong.
        Some((_, Ok(time))) if (time..time.saturating_add(DAY_IN_SECONDS)).contains(&now) => {
            return Ok(());
        }
        None | Some((_, Ok(_))) => None,
        Some((path, Err(_))) => Some(path),
    };
    match cloud_transport.empty_trash(start).await {
        Ok(position) => {
            let note = position.unwrap_or_else(|| now.to_string());
            metadata_store.set_meta(&key, &note).await
        }
        Err(error) => {
            tracing::warn!(destination_id, %error, "could not empty the trash; the next sync tries again");
            Ok(())
        }
    }
}

fn now_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ceremonies::test_support::{
        TierOneVault, create_tier_one_vault, derive_vault_keys_tier_one,
    };
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport, TRASH};

    const NOW: i64 = 1_700_000_000;

    async fn vault_with_store() -> (TierOneVault, SqlCipherMetadataStore) {
        let vault = create_tier_one_vault().await;
        let keys = derive_vault_keys_tier_one(&vault);
        let store =
            SqlCipherMetadataStore::open_with_bytes(&vault.vault_db_path, &keys.sqlcipher_key)
                .await
                .unwrap();
        (vault, store)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_the_trash_of_each_storage_is_emptied_once_a_day() {
        let (_vault, store) = vault_with_store().await;
        let [first, second] = [(); 2].map(|()| MockCloudTransport::new());
        for (cloud, now, expected, reason) in [
            (&first, NOW, 1, "it was never done"),
            (&first, NOW + DAY_IN_SECONDS - 1, 1, "it was done today"),
            (&second, NOW, 1, "each storage has its own trash"),
            (&first, NOW + DAY_IN_SECONDS, 2, "a day has passed"),
            (&first, NOW, 3, "the clock was wrong"),
        ] {
            empty_trash_at(cloud, &store, now).await.unwrap();
            assert_eq!(cloud.trash_emptied(), expected, "{reason}");
        }
    }

    /// A huge vault needs more than one sync, and a storage can be out of reach.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_a_trash_that_is_not_empty_yet_does_not_wait_for_the_next_day() {
        let (_vault, store) = vault_with_store().await;
        let cloud = MockCloudTransport::new();
        cloud
            .inject_failure(TRASH, CloudTransportErrorKind::Timeout)
            .await;
        cloud.leave_trash_at("vault/half").await;
        for (expected, started_at) in [
            (0, None),
            (1, Some(None)),
            (2, Some(Some("vault/half"))),
            (2, Some(Some("vault/half"))),
        ] {
            empty_trash_at(&cloud, &store, NOW).await.unwrap();
            assert_eq!(cloud.trash_emptied(), expected);
            let last_start = cloud.last_trash_start().await;
            assert_eq!(last_start.as_ref().map(Option::as_deref), started_at);
        }
    }
}
