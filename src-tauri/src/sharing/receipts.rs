//! The receipts that the receiver of a share leaves in the sender's cloud.

use std::path::Path;

use uuid::Uuid;

use crate::sharing::cloud::connect_to_sender;
use crate::sharing::received_remote::{DriveScope, received_remote};
use crate::sharing::{RECEIPT_BLOB_NAME, RECEIPT_PLACEHOLDER, X25519PublicKey, hpke};
use crate::storage::CloudTransport;
use crate::storage::cloud::connection::Connector;
use crate::storage::staging::temporary_file;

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
    let local_path = temporary_file(staging_directory, "receipt-check")
        .await
        .ok()?;
    let downloaded = cloud
        .download_blob(remote_path, &local_path, LARGEST_RECEIPT_BYTES)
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

/// What a receipt is for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ReceiptKind {
    Imported,
    Downloaded,
}

impl ReceiptKind {
    /// The folder for these receipts, in the folder of the share.
    fn folder(self) -> &'static str {
        match self {
            Self::Imported => "import-receipts",
            Self::Downloaded => "receipts",
        }
    }

    fn time_field(self) -> &'static str {
        match self {
            Self::Imported => "imported_at",
            Self::Downloaded => "downloaded_at",
        }
    }
}

/// Seals a receipt for the sender and puts it in the folder of the share.
///
/// # Errors
/// With a text for the log. The share itself works without a receipt.
pub(crate) async fn send_receipt(
    kind: ReceiptKind,
    share_id: &str,
    sender_public_key: &X25519PublicKey,
    cloud_endpoint: &serde_json::Value,
    staging_directory: &Path,
    connector: &Connector,
    now_unix_seconds: i64,
) -> Result<(), String> {
    let receipt = serde_json::json!({ "share_id": share_id, kind.time_field(): now_unix_seconds });
    let sealed = hpke::seal(sender_public_key, receipt.to_string().as_bytes())
        .map_err(|error| error.to_string())?;
    let remote = received_remote(DriveScope::ReadWrite, cloud_endpoint)
        .map_err(|error| error.to_string())?
        .ok_or("the provider has no receipts")?;
    let name = match remote.login.storage_type() {
        // It must replace the placeholder of the owner: the service account has no space of its own for a new
        // file.
        "drive" => RECEIPT_BLOB_NAME.to_owned(),
        _ => format!("{}.blob", Uuid::new_v4()),
    };
    let remote_path = format!("{}/{name}", kind.folder());
    let sender_cloud = connect_to_sender(connector, remote).map_err(|error| error.to_string())?;

    let local_path = temporary_file(staging_directory, "receipt")
        .await
        .map_err(|error| error.to_string())?;
    tokio::fs::write(&local_path, &sealed)
        .await
        .map_err(|error| error.to_string())?;
    let sent = sender_cloud.upload_blob(&local_path, &remote_path).await;
    let _ = tokio::fs::remove_file(&local_path).await;
    sent.map_err(|error| error.to_string())
}
