//! Sharing storage abstractions.
//! The SQLCipher implementation of this trait is in [`crate::storage::sharing`].

use async_trait::async_trait;
use uuid::Uuid;

use crate::sharing::error::SharingError;
use crate::sharing::types::{ContactId, DisplayName, X25519PublicKey};

/// Contact row shape persisted in the `contacts` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    /// Stable contact UUID.
    pub contact_id: ContactId,
    /// User-facing display label.
    pub display_name: DisplayName,
    /// Optional display-only e-mail field.
    pub email: Option<String>,
    /// X25519 recipient public key.
    pub public_key: X25519PublicKey,
    /// Unix timestamp when the contact was created.
    pub created_at: i64,
}

/// Domain representation of a row in the `received_shares` table.
///
/// Everything in it comes from the sender. The IDs aren't text, so that they can't hold a path to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedShare {
    /// Unique share identifier.
    pub share_id: Uuid,
    /// Contact identifier of the sender, or `None` if the sender is not in local contacts.
    pub sender_contact_id: Option<ContactId>,
    /// X25519 public key of the share sender.
    pub sender_public_key: X25519PublicKey,
    /// File node identifier, used to reconstruct chunk AAD.
    pub file_id: Uuid,
    /// Original file name from the share package. It can be any text, also a path.
    pub file_name: String,
    /// File key wrapped with the local key-encryption key (72 bytes).
    pub file_key_wrapped: [u8; 72],
    /// Number of chunks in the shared file.
    pub chunk_count: u32,
    /// Chunk size in bytes.
    pub chunk_size: u32,
    /// Ordered blob names of the chunks.
    pub chunk_uuids: Vec<Uuid>,
    /// Cloud endpoint metadata for locating the shared blobs.
    pub cloud_endpoint: serde_json::Value,
    /// Optional Unix timestamp when the share expires.
    pub expires_at: Option<i64>,
    /// Unix timestamp when the share was imported locally.
    pub imported_at: i64,
}

impl ReceivedShare {
    /// Returns the size of the file in bytes, or of all its chunks if the package didn't say it.
    pub fn file_size(&self) -> u64 {
        self.cloud_endpoint
            .get("_file_size")
            .and_then(|value| value.as_u64())
            .unwrap_or_else(|| u64::from(self.chunk_count) * u64::from(self.chunk_size))
    }

    /// Returns the names of the encrypted chunks, without `.blob`, in the order of the file.
    pub fn blob_names(&self) -> Vec<String> {
        let name = |uuid: &Uuid| uuid.hyphenated().to_string();
        self.chunk_uuids.iter().map(name).collect()
    }

    /// Returns whether the share can't be used any more.
    pub fn is_expired(&self, now_unix_seconds: i64) -> bool {
        self.expires_at
            .is_some_and(|expires_at| expires_at < now_unix_seconds)
    }
}

/// Domain representation of a row in the `shares` (outgoing shares) table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRecord {
    /// Unique share identifier (UUID v4 hyphenated).
    pub share_id: String,
    /// File node identifier (UUID v4 hyphenated, `nodes.node_id`).
    pub file_id: String,
    /// Recipient contact identifier.
    pub contact_id: ContactId,
    /// Groups all recipients of the same file version under one shared-blob prefix.
    pub file_share_id: String,
    /// Cloud path prefix for shared blobs (format: `shared/<file_share_id>/`).
    pub cloud_path: String,
    /// Unix timestamp when the share was created.
    pub created_at: i64,
    /// Optional Unix timestamp when the share expires (`None` = no expiry).
    pub expires_at: Option<i64>,
    /// Unix timestamp when the share was revoked (`None` = still active).
    pub revoked_at: Option<i64>,
    /// Provider-specific credential identifier for revocation (B2 key ID or Drive permission ID).
    pub download_key_id: Option<String>,
    /// Google Drive folder ID for the shared prefix, populated when provider is `drive`.
    /// Used at revocation time to call the Drive permissions API.
    pub download_folder_id: Option<String>,
    /// Whether the recipient was asked to send a receipt after downloading.
    pub receipt_requested: bool,
    /// Unix timestamp when the receipt was received (`None` = not yet received).
    pub receipt_received_at: Option<i64>,
}

/// Immutable per-`file_share_id` re-encryption snapshot persisted in the `file_shares` table.
///
/// When a file is shared it is decrypted from the vault (where it may live inside a cross-file
/// epoch blob) and re-encrypted under a fresh share file key and a fresh share `file_id`, then
/// uploaded as standalone per-chunk blobs. This snapshot records that re-encrypted layout so every
/// recipient of the same `file_share_id` seals an identical package against the same blobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileShareSnapshot {
    /// Groups all recipients of the same shared file version under one shared-blob prefix.
    pub file_share_id: String,
    /// Fresh file identifier used as chunk AAD for the re-encrypted blobs (UUID v4 hyphenated).
    pub share_file_id: String,
    /// Fresh share file key wrapped with the local key-encryption key (72 bytes).
    pub share_file_key_wrapped: [u8; 72],
    /// Ordered blob-name UUIDs of the re-encrypted chunks (UUID v4 hyphenated).
    pub chunk_uuids: Vec<String>,
    /// Chunk size in bytes used when re-encrypting.
    pub chunk_size: u32,
    /// Plaintext size of the shared file in bytes.
    pub file_size: u64,
    /// Original file name carried into the recipient package.
    pub file_name: String,
    /// Unix timestamp when the snapshot was created.
    pub created_at: i64,
}

/// Persistence boundary for identity, contacts, and received-shares operations.
#[async_trait]
pub trait SharingStore: Send + Sync {
    /// Returns the vault owner's X25519 public key.
    async fn get_own_public_key(&self) -> Result<X25519PublicKey, SharingError>;

    /// Inserts one contact row.
    async fn insert_contact(&self, contact: &Contact) -> Result<(), SharingError>;

    /// Fetches one contact row by identifier.
    async fn get_contact(&self, contact_id: ContactId) -> Result<Contact, SharingError>;

    /// Lists all contacts in deterministic order.
    async fn list_contacts(&self) -> Result<Vec<Contact>, SharingError>;

    /// Deletes one contact row by identifier.
    async fn delete_contact(&self, contact_id: ContactId) -> Result<(), SharingError>;

    /// Inserts one received-share row.
    async fn insert_received_share(&self, row: &ReceivedShare) -> Result<(), SharingError>;

    /// Fetches one received-share row by share identifier.
    async fn get_received_share(&self, share_id: &str) -> Result<ReceivedShare, SharingError>;

    /// Lists all received shares in deterministic order.
    async fn list_received_shares(&self) -> Result<Vec<ReceivedShare>, SharingError>;

    /// Inserts one outgoing share. The first share of a file comes with its re-encryption snapshot, and every other
    /// one needs that it is still there. This is one step, because somebody can revoke the other shares meanwhile.
    ///
    /// Returns `ShareNotFound` if the snapshot is gone.
    async fn insert_share(
        &self,
        share: &ShareRecord,
        new_snapshot: Option<&FileShareSnapshot>,
    ) -> Result<(), SharingError>;

    /// Fetches one outgoing share row by share identifier.
    async fn get_share(&self, share_id: &str) -> Result<ShareRecord, SharingError>;

    /// Lists all share rows for a given file, in deterministic order.
    async fn list_shares_by_file(&self, file_id: &str) -> Result<Vec<ShareRecord>, SharingError>;

    /// Lists only active (non-revoked) share rows for a given file.
    async fn list_active_shares_by_file(
        &self,
        file_id: &str,
    ) -> Result<Vec<ShareRecord>, SharingError>;

    /// Lists only active share rows for a given `file_share_id`.
    async fn list_active_shares_by_file_share_id(
        &self,
        file_share_id: &str,
    ) -> Result<Vec<ShareRecord>, SharingError>;

    /// Sets `revoked_at` timestamp on a share row (only if currently active).
    ///
    /// Returns `ShareNotFound` if the share_id does not exist, or
    /// `ShareAlreadyRevoked` if `revoked_at IS NOT NULL`.
    async fn set_share_revoked_at(
        &self,
        share_id: &str,
        revoked_at: i64,
    ) -> Result<(), SharingError>;

    /// Removes the snapshot of a share, with the wrapped key, if no other active share uses it. Returns whether nobody
    /// else does, also when the snapshot was gone already.
    ///
    /// After this, no new share can use the encrypted parts any more, so they can be deleted.
    async fn remove_unshared_snapshot(&self, share_id: &str) -> Result<bool, SharingError>;

    /// Fetches the re-encryption snapshot for a `file_share_id`, or `None` if absent.
    async fn get_file_share(
        &self,
        file_share_id: &str,
    ) -> Result<Option<FileShareSnapshot>, SharingError>;
}
