//! Reads the receipts that the receiver of a share leaves in the cloud.

use std::path::Path;

use uuid::Uuid;

use crate::sharing::{RECEIPT_PLACEHOLDER, hpke};
use crate::storage::CloudTransport;

/// Much more than a receipt has. The receiver can write anything in its place, so larger files aren't
/// downloaded.
const LARGEST_RECEIPT_BYTES: u64 = 4096;

/// Returns the time that a receipt has in `time_field`, or `None` if the file isn't a receipt, for example
/// because the receiver hasn't replaced the placeholder yet.
pub(crate) async fn read_receipt(
    cloud: &dyn CloudTransport,
    remote_path: &str,
    private_key: &[u8; 32],
    staging_directory: &Path,
    time_field: &str,
) -> Option<i64> {
    let local_path = staging_directory.join(format!("receipt-check-{}.blob", Uuid::new_v4()));
    let downloaded = cloud
        .download_blob_up_to(remote_path, &local_path, LARGEST_RECEIPT_BYTES)
        .await;
    if let Err(error) = downloaded {
        tracing::debug!(%remote_path, %error, "receipt: download failed");
        return None;
    }
    let bytes = tokio::fs::read(&local_path).await;
    let _ = tokio::fs::remove_file(&local_path).await;
    let bytes = bytes.ok()?;

    // The owner pre-creates the receipt blob with this sentinel; skip it
    // until the recipient overwrites it with a real sealed receipt.
    if bytes == RECEIPT_PLACEHOLDER {
        return None;
    }

    let plaintext = hpke::open(private_key, &bytes)
        .inspect_err(|error| tracing::warn!(%remote_path, %error, "receipt HPKE open failed"))
        .ok()?;
    let receipt: serde_json::Value = serde_json::from_slice(&plaintext).ok()?;
    receipt.get(time_field)?.as_i64()
}
