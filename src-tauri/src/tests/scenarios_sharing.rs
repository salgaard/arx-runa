//! Scenario tests: file sharing (Use Case 4 — Personal File Sharing).
//!
//! Tests the share package round trip: sender creates a package → recipient imports it →
//! recipient can unwrap the original file key.

use super::vault_of;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use tauri::Manager as _;
use tauri::ipc::Channel;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::auth::Tier;
use crate::auth::ceremonies::test_support::{
    TEST_CHUNK_SIZE_BYTES, VaultOnDisk, create_vault_on_disk, temp_dir,
};
use crate::crypto::{FileId, KeyEncryptionKey, WrappedFileKey, generate_file_key, unwrap_file_key};
use crate::sharing::cloud::{CreateShareRequest, prepare_share};
use crate::sharing::{
    Contact, ContactId, DisplayName, FileShareSnapshot, ReceivedFiles, ReceivedShare, ShareRecord,
    SharingError, SharingStore, X25519PublicKey, create_share_package, import_share_package,
};
use crate::storage::cloud::connection::Connector;
use crate::storage::cloud::mock::MockCloudTransport;
use crate::storage::mock::MockMetadataStore;
use crate::storage::pipeline::LARGEST_BLOB_BYTES;
use crate::storage::{CloudTransport, MetadataStore, Node, NodeType, upload_file};
use crate::tests::scenarios_two_devices::{contents_of, restore};
use crate::ui::error::IpcError;
use crate::ui::sharing_commands::{
    check_share_receipts, download_received_share, get_received_share_content, import_share,
    list_received_shares,
};
use crate::ui::state::AppState;
use crate::ui::types::DownloadReceivedShareResponse;
use crate::ui::vault_paths::vault_staging_dir;

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

/// Minimal in-memory sharing store for scenario tests.
struct FakeSharingStore {
    owner_public_key: X25519PublicKey,
    received_shares: Arc<Mutex<Vec<ReceivedShare>>>,
    file_shares: Arc<Mutex<Vec<FileShareSnapshot>>>,
    contacts: Arc<Mutex<Vec<Contact>>>,
    shares: Arc<Mutex<Vec<ShareRecord>>>,
}

impl FakeSharingStore {
    /// Builds an empty store owned by `owner_public_key`.
    fn empty(owner_public_key: X25519PublicKey) -> Self {
        Self {
            owner_public_key,
            received_shares: Arc::new(Mutex::new(vec![])),
            file_shares: Arc::new(Mutex::new(vec![])),
            contacts: Arc::new(Mutex::new(vec![])),
            shares: Arc::new(Mutex::new(vec![])),
        }
    }
}

#[async_trait]
impl SharingStore for FakeSharingStore {
    async fn get_own_public_key(&self) -> Result<X25519PublicKey, SharingError> {
        Ok(self.owner_public_key)
    }

    async fn insert_contact(&self, contact: &Contact) -> Result<(), SharingError> {
        self.contacts.lock().await.push(contact.clone());
        Ok(())
    }

    async fn get_contact(&self, contact_id: ContactId) -> Result<Contact, SharingError> {
        self.contacts
            .lock()
            .await
            .iter()
            .find(|c| c.contact_id == contact_id)
            .cloned()
            .ok_or(SharingError::ContactNotFound)
    }

    async fn list_contacts(&self) -> Result<Vec<Contact>, SharingError> {
        unimplemented!()
    }

    async fn delete_contact(&self, _contact_id: ContactId) -> Result<(), SharingError> {
        unimplemented!()
    }

    async fn insert_received_share(&self, row: &ReceivedShare) -> Result<(), SharingError> {
        self.received_shares.lock().await.push(row.clone());
        Ok(())
    }

    async fn get_received_share(&self, share_id: &str) -> Result<ReceivedShare, SharingError> {
        self.received_shares
            .lock()
            .await
            .iter()
            .find(|s| s.share_id.to_string() == share_id)
            .cloned()
            .ok_or(SharingError::ReceivedShareNotFound)
    }

    async fn list_received_shares(&self) -> Result<Vec<ReceivedShare>, SharingError> {
        Ok(self.received_shares.lock().await.clone())
    }

    async fn insert_share(
        &self,
        share: &ShareRecord,
        new_snapshot: Option<&FileShareSnapshot>,
    ) -> Result<(), SharingError> {
        self.file_shares.lock().await.extend(new_snapshot.cloned());
        self.shares.lock().await.push(share.clone());
        Ok(())
    }

    async fn get_share(&self, share_id: &str) -> Result<ShareRecord, SharingError> {
        self.shares
            .lock()
            .await
            .iter()
            .find(|s| s.share_id == share_id)
            .cloned()
            .ok_or(SharingError::ShareNotFound)
    }

    async fn list_shares_by_file(&self, file_id: &str) -> Result<Vec<ShareRecord>, SharingError> {
        Ok(self
            .shares
            .lock()
            .await
            .iter()
            .filter(|s| s.file_id == file_id)
            .cloned()
            .collect())
    }

    async fn list_active_shares_by_file(
        &self,
        file_id: &str,
    ) -> Result<Vec<ShareRecord>, SharingError> {
        Ok(self
            .shares
            .lock()
            .await
            .iter()
            .filter(|s| s.file_id == file_id && s.revoked_at.is_none())
            .cloned()
            .collect())
    }

    async fn list_active_shares_by_file_share_id(
        &self,
        file_share_id: &str,
    ) -> Result<Vec<ShareRecord>, SharingError> {
        Ok(self
            .shares
            .lock()
            .await
            .iter()
            .filter(|s| s.file_share_id == file_share_id && s.revoked_at.is_none())
            .cloned()
            .collect())
    }

    async fn remove_unshared_snapshot(&self, _share_id: &str) -> Result<bool, SharingError> {
        unimplemented!()
    }

    async fn set_share_revoked_at(
        &self,
        _share_id: &str,
        _revoked_at: i64,
    ) -> Result<(), SharingError> {
        unimplemented!()
    }

    async fn get_file_share(
        &self,
        file_share_id: &str,
    ) -> Result<Option<FileShareSnapshot>, SharingError> {
        Ok(self
            .file_shares
            .lock()
            .await
            .iter()
            .find(|s| s.file_share_id == file_share_id)
            .cloned())
    }
}

/// Generates a fresh X25519 keypair and returns `(secret_bytes, public_key)`.
fn make_x25519_keypair() -> ([u8; 32], X25519PublicKey) {
    use x25519_dalek::{PublicKey, StaticSecret};
    let secret_bytes: [u8; 32] = rand::random();
    let secret = StaticSecret::from(secret_bytes);
    let public = PublicKey::from(&secret);
    (secret_bytes, X25519PublicKey::new(*public.as_bytes()))
}

// ---------------------------------------------------------------------------
// UC4: share package round trip
// ---------------------------------------------------------------------------

/// Full round trip: sender seals a share package from a re-encryption snapshot → recipient
/// imports it → recipient can unwrap the fresh share key with their own KEK.
#[tokio::test(flavor = "multi_thread")]
async fn test_share_package_round_trip_recipient_decrypts_file_key() {
    // Keys
    let recipient_kek = KeyEncryptionKey::from_bytes([0xBB; 32]);

    // X25519 keypairs
    let (sender_secret_bytes, sender_public_key) = make_x25519_keypair();
    let _ = sender_secret_bytes; // sender secret not needed for create
    let (recipient_secret_bytes, recipient_public_key) = make_x25519_keypair();

    // Fresh share key — re-encryption uses a key independent of any vault file key.
    let share_file_key = generate_file_key();
    let share_file_uuid = Uuid::new_v4();

    // The re-encryption snapshot the sender would have produced for this file.
    let snapshot = FileShareSnapshot {
        file_share_id: Uuid::new_v4().hyphenated().to_string(),
        share_file_id: share_file_uuid.hyphenated().to_string(),
        share_file_key_wrapped: [0u8; 72],
        chunk_uuids: vec![Uuid::new_v4().hyphenated().to_string()],
        chunk_size: 4_194_304,
        file_size: 1024,
        file_name: "shared-document.pdf".to_owned(),
        created_at: 0,
    };

    // Sharing stores
    let sender_sharing_store = FakeSharingStore::empty(sender_public_key);
    let recipient_sharing_store = FakeSharingStore::empty(recipient_public_key);

    // Sender seals the package from the snapshot + fresh share key.
    let wire = create_share_package(
        &recipient_public_key,
        None,
        serde_json::json!({}),
        &snapshot,
        &share_file_key,
        &sender_sharing_store,
    )
    .await
    .expect("create_share_package must succeed");

    // Recipient imports the package.
    let received_share = import_share_package(
        &wire,
        &recipient_secret_bytes,
        &recipient_kek,
        &recipient_sharing_store,
        1_700_000_000,
    )
    .await
    .expect("import_share_package must succeed");

    // The recipient's stored wrapped key must unwrap (under their own KEK) to the share key.
    let share_file_id = FileId::from_uuid(received_share.file_id);
    let recovered_key = unwrap_file_key(
        &WrappedFileKey::new(received_share.file_key_wrapped),
        &share_file_id,
        &recipient_kek,
    )
    .expect("file key must unwrap with recipient KEK");

    assert_eq!(
        recovered_key.expose(),
        share_file_key.expose(),
        "recovered key must match the fresh share key the sender re-encrypted under"
    );
    assert_eq!(received_share.file_id.to_string(), snapshot.share_file_id);
    assert_eq!(received_share.file_name, "shared-document.pdf");
}

/// Regression (UC4): sharing a file packed into a *cross-file* epoch blob.
///
/// Two files are packed into a single epoch blob via the production flush path. Sharing one of
/// them must re-encrypt only that file's bytes under a fresh share key, so the recipient recovers
/// exactly the shared file's plaintext — never the co-packed file, never the vault's epoch key.
/// This reproduces the original "decryption failed" bug, where the recipient decrypted the epoch
/// blob with the file's own id/key instead of the epoch's, and would have leaked the co-packed
/// file had decryption ever succeeded.
#[tokio::test(flavor = "multi_thread")]
async fn test_share_epoch_packed_file_recipient_recovers_only_shared_plaintext() {
    use crate::crypto::{Blake3Hash, ChunkIndex, decrypt_chunk, verify_checksum};
    use crate::storage::vault_ops::flush_epoch_buffer;
    use zeroize::Zeroizing;

    let now = 1_700_000_000_i64;
    let chunk_size: u64 = 4_194_304; // MockMetadataStore default chunk_size_bytes

    let sender_kek = KeyEncryptionKey::from_bytes([0xAA; 32]);
    let recipient_kek = KeyEncryptionKey::from_bytes([0xBB; 32]);
    let (recipient_secret, recipient_public) = make_x25519_keypair();
    let (_sender_secret, sender_public) = make_x25519_keypair();

    let staging = temp_dir();

    // Two distinct files that will be packed into a single epoch blob.
    let other_plaintext =
        b"co-packed unrelated file that must never leak to the recipient".to_vec();
    let shared_plaintext =
        b"the secret shared file payload that the recipient should recover".to_vec();

    let other_node_id = Uuid::new_v4();
    let shared_node_id = Uuid::new_v4();
    let other_node = Node::new(
        other_node_id,
        None,
        NodeType::File,
        "other.bin".to_owned(),
        now,
        now,
        other_plaintext.len() as u64,
        Some([0x11; 72]),
    );
    let shared_node = Node::new(
        shared_node_id,
        None,
        NodeType::File,
        "shared.bin".to_owned(),
        now,
        now,
        shared_plaintext.len() as u64,
        Some([0x22; 72]),
    );

    let metadata_store = MockMetadataStore::new();
    metadata_store
        .insert_file_node_and_stage_epoch_entry(
            &other_node,
            Zeroizing::new(other_plaintext.clone()),
        )
        .await
        .expect("stage other file");
    metadata_store
        .insert_file_node_and_stage_epoch_entry(
            &shared_node,
            Zeroizing::new(shared_plaintext.clone()),
        )
        .await
        .expect("stage shared file");

    flush_epoch_buffer(&metadata_store, &sender_kek, staging.path(), chunk_size)
        .await
        .expect("flush epoch buffer");

    // Confirm the fixture really packed both files into one shared epoch blob.
    let shared_chunks = metadata_store
        .get_chunks(shared_node_id)
        .await
        .expect("shared chunks");
    assert_eq!(shared_chunks.len(), 1);
    assert!(
        shared_chunks[0].epoch_blob_id.is_some(),
        "shared file must be epoch-packed"
    );
    let other_chunks = metadata_store
        .get_chunks(other_node_id)
        .await
        .expect("other chunks");
    assert_eq!(
        other_chunks[0].epoch_blob_id, shared_chunks[0].epoch_blob_id,
        "both files must share one epoch blob"
    );

    // Sender shares the epoch-packed file with a contact.
    let cloud = MockCloudTransport::new();
    let contact_id = ContactId::from_uuid(Uuid::new_v4());
    let sender_store = FakeSharingStore::empty(sender_public);
    sender_store
        .insert_contact(&Contact {
            contact_id,
            display_name: DisplayName::new("Recipient").expect("display name"),
            email: None,
            public_key: recipient_public,
            created_at: now,
        })
        .await
        .expect("seed contact");

    let output = prepare_share(
        CreateShareRequest {
            file_id: shared_node_id,
            contact_id,
            expires_at: None,
            now_unix_seconds: now,
        },
        &metadata_store,
        &sender_store,
        &cloud,
        &sender_kek,
        staging.path(),
        None,
    )
    .await
    .expect("an epoch-packed file must be shared");

    // Recipient imports the package.
    let recipient_store = FakeSharingStore::empty(recipient_public);
    let received = import_share_package(
        &output.wire_bytes,
        &recipient_secret,
        &recipient_kek,
        &recipient_store,
        now,
    )
    .await
    .expect("import must succeed");

    // The shared file_id must be a fresh identifier, not the vault node id.
    assert_ne!(received.file_id, shared_node_id);

    // Recipient reconstructs the file from the shared blobs using the package's fresh key.
    let share_file_id = FileId::from_uuid(received.file_id);
    let share_key = unwrap_file_key(
        &WrappedFileKey::new(received.file_key_wrapped),
        &share_file_id,
        &recipient_kek,
    )
    .expect("unwrap fresh share key");

    let path_prefix = received.cloud_endpoint["path_prefix"]
        .as_str()
        .expect("path_prefix present")
        .to_owned();
    let file_size = received.cloud_endpoint["_file_size"]
        .as_u64()
        .expect("file_size present");

    let download_dir = temp_dir();
    let recipient_chunk_size = received.chunk_size as usize;
    let mut recovered: Vec<u8> = Vec::new();
    for (index, blob_uuid) in received.chunk_uuids.iter().enumerate() {
        let remote = format!("{path_prefix}{blob_uuid}.blob");
        let local = download_dir.path().join(format!("{blob_uuid}.blob"));
        cloud
            .download_blob(&remote, &local, LARGEST_BLOB_BYTES)
            .await
            .expect("download shared blob");
        let blob_bytes = tokio::fs::read(&local).await.expect("read shared blob");
        let hash: [u8; 32] = blake3::hash(&blob_bytes).into();
        let verified = verify_checksum(blob_bytes, &Blake3Hash(hash)).expect("verify checksum");
        let padded = decrypt_chunk(
            verified,
            &share_key,
            &share_file_id,
            ChunkIndex::new(index as u32),
        )
        .expect("decrypt shared chunk with fresh key");
        let take = (file_size as usize)
            .saturating_sub(index * recipient_chunk_size)
            .min(padded.len());
        recovered.extend_from_slice(&padded[..take]);
    }

    assert_eq!(
        recovered, shared_plaintext,
        "recipient must recover exactly the shared file's plaintext"
    );
}

// ---------------------------------------------------------------------------
// UC4: the receiver opens and saves the file
// ---------------------------------------------------------------------------

/// A vault that has imported a file from another vault, behind the commands that the window calls.
struct VaultWithReceivedFile {
    app: tauri::App<tauri::test::MockRuntime>,
    share_id: String,
    staging_directory: PathBuf,
    /// The cloud of the sender, where the file is.
    cloud: MockCloudTransport,
}

impl VaultWithReceivedFile {
    /// Shares a file with these contents from one vault, and imports it in another one.
    async fn new(file_name: &str, contents: &[u8]) -> Self {
        let sender = create_vault_on_disk(Tier::One).await;
        Self::from(sender, file_name, contents).await
    }

    async fn from(sender: VaultOnDisk, file_name: &str, contents: &[u8]) -> Self {
        let receiver = create_vault_on_disk(Tier::One).await;
        let package = share_file_with(&sender, &receiver, file_name, contents).await;
        let vault_id = receiver.vault_id.to_uuid().to_string();
        let app = open_in_app(receiver, &sender.cloud).await;

        let directory = temp_dir();
        let package_path = directory.path().join("package.arxshare");
        std::fs::write(&package_path, package).expect("the package must be saved");
        let imported = import_share(package_path, vault_of(&app), app.state())
            .await
            .expect("the package must be imported");
        Self {
            app,
            share_id: imported.share_id,
            staging_directory: vault_staging_dir(&vault_id),
            cloud: sender.cloud,
        }
    }

    /// Returns the paths of the encrypted chunks in the cloud, in the order of the file.
    async fn chunks_in_cloud(&self) -> Vec<String> {
        let share = self.share().await;
        let folder = share.cloud_endpoint["path_prefix"]
            .as_str()
            .expect("the share must have a folder")
            .to_owned();
        let path = |name: &String| format!("{folder}{name}.blob");
        share.blob_names().iter().map(path).collect()
    }

    /// Returns the share as the vault has saved it.
    async fn share(&self) -> ReceivedShare {
        let state = self.app.state::<AppState>();
        let store = state.session_manager.get_metadata_store().await.unwrap();
        store
            .get_received_share(&self.share_id)
            .await
            .expect("the share must be saved")
    }

    /// Changes the saved share, as if the package had said something else.
    async fn change_share(&self, change: &str) {
        let state = self.app.state::<AppState>();
        let store = state.session_manager.get_metadata_store().await.unwrap();
        let statement = format!("UPDATE received_shares SET {change}");
        store
            .with_connection_blocking(move |conn| {
                conn.execute(&statement, [])
                    .map_err(crate::storage::StorageError::from_rusqlite)
            })
            .await
            .expect("the share must be changed");
    }

    /// Opens the file in the window, and returns its contents.
    async fn preview(&self) -> Result<Vec<u8>, IpcError> {
        let content = get_received_share_content(
            self.share_id.clone(),
            vault_of(&self.app),
            self.app.state(),
        )
        .await?;
        let bytes = BASE64_STANDARD
            .decode(content.data_base64)
            .expect("the contents must be base64");
        assert_eq!(content.size_bytes, bytes.len() as u64);
        Ok(bytes)
    }

    /// Saves the file.
    async fn save(&self, destination: &Path) -> Result<DownloadReceivedShareResponse, IpcError> {
        download_received_share(
            self.share_id.clone(),
            destination
                .to_str()
                .expect("the path must be text")
                .to_owned(),
            Channel::new(|_| Ok(())),
            vault_of(&self.app),
            self.app.state(),
        )
        .await
    }

    /// Checks that nothing of the file is left in the vault's folder, and locks the vault: Tauri never drops
    /// the state of a test app, so the database would stay open.
    async fn finish(self) {
        // It is made when something is fetched.
        let mut left = if self.staging_directory.exists() {
            names_in(&self.staging_directory)
        } else {
            Vec::new()
        };
        left.retain(|name| !["pending", "cache"].contains(&name.as_str()));
        assert!(left.is_empty(), "left in the vault's folder: {left:?}");
        let received = self.staging_directory.join("cache/received");
        assert!(!received.exists() || names_in(&received).is_empty());
        let state = self.app.state::<AppState>();
        state.session_manager.lock().await;
    }
}

/// Puts an open vault behind the commands that the window calls, with this cloud as its storage.
async fn open_in_app(
    vault: VaultOnDisk,
    cloud: &MockCloudTransport,
) -> tauri::App<tauri::test::MockRuntime> {
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(vault.session);
    state.session_manager.use_storage(Arc::new(cloud.clone()));
    let app = tauri::test::mock_app();
    app.manage(state);
    app
}

/// Uploads a file to the sender's vault, and returns the package that shares it with the receiver.
async fn share_file_with(
    sender: &VaultOnDisk,
    receiver: &VaultOnDisk,
    file_name: &str,
    contents: &[u8],
) -> Vec<u8> {
    try_to_share_file(sender, receiver, file_name, contents)
        .await
        .expect("the file must be shared")
}

async fn try_to_share_file(
    sender: &VaultOnDisk,
    receiver: &VaultOnDisk,
    file_name: &str,
    contents: &[u8],
) -> Result<Vec<u8>, SharingError> {
    let now = 1_700_000_000;
    let store = sender.open_store().await;
    let key_encryption_key = sender
        .session
        .with_key_encryption_key(|key| KeyEncryptionKey::from_bytes(*key))
        .await
        .expect("the vault must be open");
    let staging_directory = sender.directory.join("staging");
    let pending_directory = staging_directory.join("pending");
    std::fs::create_dir_all(&pending_directory).expect("the folder must be made");

    let directory = temp_dir();
    let source = directory.path().join(file_name);
    std::fs::write(&source, contents).expect("the file must be saved");
    let file_id = Uuid::new_v4();
    upload_file(
        &source,
        file_id,
        None,
        file_name,
        now,
        now,
        &*store,
        &key_encryption_key,
        &pending_directory,
        None,
    )
    .await
    .expect("the file must be uploaded");

    let contact_id = ContactId::from_uuid(Uuid::new_v4());
    let public_key = receiver
        .open_store()
        .await
        .get_own_public_key()
        .await
        .expect("the receiver must have a key");
    store
        .insert_contact(&Contact {
            contact_id,
            display_name: DisplayName::new("Receiver").expect("the name must be valid"),
            email: None,
            public_key,
            created_at: now,
        })
        .await
        .expect("the contact must be saved");
    let share = prepare_share(
        CreateShareRequest {
            file_id,
            contact_id,
            expires_at: None,
            now_unix_seconds: now,
        },
        &*store,
        &*store,
        &sender.cloud,
        &key_encryption_key,
        &staging_directory,
        None,
    )
    .await?;
    let package = share.wire_bytes.clone();
    share.save(&*store, &key_encryption_key).await?;
    Ok(package)
}

/// If the vault's folder is in the trash, the app tells the user to delete the new one that rclone has made. A
/// share there would be lost.
#[tokio::test(flavor = "multi_thread")]
async fn test_file_is_not_shared_from_a_storage_that_was_emptied() {
    let sender = create_vault_on_disk(Tier::One).await;
    let receiver = create_vault_on_disk(Tier::One).await;
    // Before the first sync, the storage is empty too.
    share_file_with(&sender, &receiver, "first.txt", b"first").await;
    sender.sync_with(&sender.cloud).await.expect("sync");
    restore(&sender.cloud, &BTreeMap::new()).await;

    let result = try_to_share_file(&sender, &receiver, "second.txt", b"second").await;

    let message = IpcError::from(result.expect_err("the storage is empty")).to_string();
    assert!(message.contains("no longer in its storage"), "{message}");
    assert!(contents_of(&sender.cloud).await.is_empty());
}

/// Returns the names of the files and folders in a folder.
pub(super) fn names_in(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .expect("the folder must be readable")
        .map(|entry| {
            let name = entry.expect("the entry must be readable").file_name();
            name.to_string_lossy().into_owned()
        })
        .collect();
    names.sort_unstable();
    names
}

/// Contents of two and a half chunks, in which every chunk is different.
pub(super) fn contents_of_several_chunks() -> Vec<u8> {
    let length = TEST_CHUNK_SIZE_BYTES as usize * 5 / 2;
    (0..length).map(|index| (index / 1000) as u8).collect()
}

/// What the window shows and what is saved must both be the file that was shared.
#[tokio::test(flavor = "multi_thread")]
async fn test_received_file_with_several_chunks_opens_and_saves_unchanged() {
    let contents = contents_of_several_chunks();
    let vault = VaultWithReceivedFile::new("report.txt", &contents).await;
    let directory = temp_dir();
    let destination = directory.path().join("report.txt");

    let shown = vault.preview().await.expect("the file must open");
    let saved = vault
        .save(&destination)
        .await
        .expect("the file must be saved");

    assert!(shown == contents, "the window shows something else");
    assert_eq!(saved.file_name, "report.txt");
    let on_disk = std::fs::read(&destination).expect("the saved file must be readable");
    assert!(on_disk == contents, "something else was saved");
    assert_eq!(names_in(directory.path()), ["report.txt"]);
    vault.finish().await;
}

/// The file is first written under another name. That must not be the name of a file that the user has.
#[tokio::test(flavor = "multi_thread")]
async fn test_save_received_file_next_to_a_tmp_file_keeps_it() {
    let vault = VaultWithReceivedFile::new("photo.txt", b"the shared file").await;
    let directory = temp_dir();
    let own_file = directory.path().join("photo.tmp");
    std::fs::write(&own_file, b"a file of the user").expect("the file must be saved");

    let destination = directory.path().join("photo.txt");
    vault
        .save(&destination)
        .await
        .expect("the file must be saved");

    assert_eq!(names_in(directory.path()), ["photo.tmp", "photo.txt"]);
    assert_eq!(std::fs::read(&own_file).unwrap(), b"a file of the user");
    assert_eq!(std::fs::read(&destination).unwrap(), b"the shared file");
    vault.finish().await;
}

/// Checks that the file can't be opened or saved, and that saving it keeps the file that has its name.
async fn assert_refused(vault: &VaultWithReceivedFile, expected: &IpcError, why: &str) {
    let expected = format!("{expected:?}");
    let directory = temp_dir();
    let destination = directory.path().join("report.txt");
    std::fs::write(&destination, b"an older report").expect("the file must be saved");

    let opened = vault.preview().await.expect_err(why);
    let saved = vault.save(&destination).await.expect_err(why);

    assert_eq!(format!("{opened:?}"), expected, "{why}");
    assert_eq!(format!("{saved:?}"), expected, "{why}");
    assert_eq!(names_in(directory.path()), ["report.txt"], "{why}");
    assert_eq!(
        std::fs::read(&destination).unwrap(),
        b"an older report",
        "{why}"
    );
}

/// A share package has no checksums, so the encryption must find every change. The first chunks can already
/// be written then, and nothing of them may stay.
#[tokio::test(flavor = "multi_thread")]
async fn test_damaged_received_file_is_refused_and_leaves_nothing() {
    let vault = VaultWithReceivedFile::new("report.txt", &contents_of_several_chunks()).await;
    let chunks = vault.chunks_in_cloud().await;
    let [first, second, last] = chunks.as_slice() else {
        panic!("the file must have three chunks: {chunks:?}");
    };
    let directory = temp_dir();
    let path = directory.path().join("chunk");
    let refused = IpcError::InternalError("Decryption failed".into());

    vault
        .cloud
        .download_blob(last, &path, LARGEST_BLOB_BYTES)
        .await
        .unwrap();
    let intact = std::fs::read(&path).unwrap();
    let mut changed = intact.clone();
    changed[1000] ^= 1;
    for (bytes, why) in [
        (changed.as_slice(), "one bit was changed"),
        (&intact[..intact.len() - 1], "the end is missing"),
    ] {
        std::fs::write(&path, bytes).unwrap();
        vault.cloud.upload_blob(&path, last).await.unwrap();
        assert_refused(&vault, &refused, why).await;
    }

    std::fs::write(&path, &intact).unwrap();
    vault.cloud.upload_blob(&path, last).await.unwrap();
    vault.preview().await.expect("the intact file must open");

    vault
        .cloud
        .download_blob(first, &path, LARGEST_BLOB_BYTES)
        .await
        .unwrap();
    vault.cloud.upload_blob(&path, second).await.unwrap();
    assert_refused(&vault, &refused, "a chunk is in the wrong place").await;
    vault.finish().await;
}

/// The sender's cloud can hold something else than the package says. It must not fill the disk.
#[tokio::test(flavor = "multi_thread")]
async fn test_received_file_with_chunks_of_another_size_is_refused_and_large_ones_are_not_downloaded()
 {
    let vault = VaultWithReceivedFile::new("report.txt", b"the shared file").await;
    let chunks = vault.chunks_in_cloud().await;
    let directory = temp_dir();
    let path = directory.path().join("chunk");
    let chunk_length = TEST_CHUNK_SIZE_BYTES as usize + 40;
    let too_large = IpcError::CloudError("Cloud share operation failed".into());
    let damaged = IpcError::InternalError("Decryption failed".into());

    for (length, refused, why) in [
        (chunk_length + 1, &too_large, "it is one byte larger"),
        (chunk_length * 20, &too_large, "it is much larger"),
        (0, &damaged, "it is empty"),
    ] {
        std::fs::write(&path, vec![0u8; length]).unwrap();
        vault.cloud.upload_blob(&path, &chunks[0]).await.unwrap();
        assert_refused(&vault, refused, why).await;
    }

    assert!(vault.cloud.largest_download() <= chunk_length);
    vault.finish().await;
}

/// The ID of a share comes from the sender. On Windows, `x/../../other` is a path to another folder.
#[tokio::test(flavor = "multi_thread")]
async fn test_share_id_that_is_a_path_does_not_touch_other_files() {
    let vault = VaultWithReceivedFile::new("report.txt", b"the shared file").await;
    let other_directory = vault.staging_directory.parent().unwrap().join("other");
    std::fs::create_dir_all(&other_directory).unwrap();
    let other_file = other_directory.join("mine.conf");
    std::fs::write(&other_file, b"settings of another program").unwrap();
    let share_id = "x/../../other/mine";
    vault
        .change_share(&format!(
            "share_id = '{share_id}', cloud_endpoint = json_set(cloud_endpoint, \
             '$.provider', 'b2', '$.bucket', 'bucket', '$.key_id', 'id', '$.application_key', 'key')"
        ))
        .await;

    let state = vault.app.state::<AppState>();
    let key_encryption_key = state
        .session_manager
        .with_key_encryption_key(|key| KeyEncryptionKey::from_bytes(*key))
        .await
        .expect("the vault must be open");
    let received_files = ReceivedFiles {
        sharing_store: state.session_manager.get_metadata_store().await.unwrap(),
        cloud: &vault.cloud,
        key_encryption_key: &key_encryption_key,
        staging_directory: &vault.staging_directory,
        connector: Some(Connector {
            rclone_binary_path: other_directory.join("no rclone here"),
            connections: state.session_manager.connections(),
        }),
    };
    received_files
        .open(share_id, 1_700_000_000)
        .await
        .expect_err("the share must be refused");

    assert_eq!(names_in(&other_directory), ["mine.conf"]);
    let contents = std::fs::read(&other_file).unwrap();
    assert_eq!(contents, b"settings of another program");
    let listed = list_received_shares(vault.app.state()).await;
    assert!(listed.unwrap().is_empty(), "the share must not be shown");
    vault.finish().await;
}

/// Such a file has no encrypted parts yet. An empty one arrived as 4 MiB of zeros (issue 109).
#[tokio::test(flavor = "multi_thread")]
async fn test_small_file_that_is_not_packed_yet_can_be_shared_unless_it_is_empty() {
    let sender = create_vault_on_disk(Tier::One).await;
    let store = sender.open_store().await;
    store
        .with_connection_blocking(|conn| {
            let enable =
                "UPDATE manifest_meta SET value = 'true' WHERE key = 'epoch_buffer_enabled'";
            conn.execute_batch(enable)
                .map_err(crate::storage::StorageError::from_rusqlite)
        })
        .await
        .unwrap();
    let receiver = create_vault_on_disk(Tier::One).await;
    let empty = try_to_share_file(&sender, &receiver, "empty.txt", b"").await;
    let error = empty.expect_err("it must be refused").to_string();
    assert!(error.contains("empty"), "{error}");

    let vault = VaultWithReceivedFile::from(sender, "note.txt", b"a small file").await;

    assert_eq!(store.get_epoch_buffer_count().await.unwrap(), 2);
    assert_eq!(vault.preview().await.unwrap(), b"a small file");
    vault.finish().await;
}

/// The receiver of a share can write anything where the sender looks for receipts.
#[tokio::test(flavor = "multi_thread")]
async fn test_receipts_are_read_and_large_ones_are_not_downloaded() {
    let sender = create_vault_on_disk(Tier::One).await;
    let receiver = create_vault_on_disk(Tier::One).await;
    share_file_with(&sender, &receiver, "report.txt", b"the shared file").await;
    let sender_key = sender.open_store().await.get_own_public_key().await;
    let sender_key = sender_key.unwrap();
    let cloud = sender.cloud.clone();
    let app = open_in_app(sender, &cloud).await;
    let chunks = cloud.list_blobs("shared/").await.unwrap();
    let (folder, _) = chunks[0].rsplit_once('/').unwrap();

    let directory = temp_dir();
    let path = directory.path().join("receipt");
    let receipt = |field: &str| {
        let receipt = serde_json::json!({ "share_id": "any", field: 1_700_000_100 });
        let receipt = serde_json::to_vec(&receipt).unwrap();
        crate::sharing::hpke::seal(&sender_key, &receipt).unwrap()
    };
    for (remote_path, contents) in [
        ("receipts/large.blob", vec![0u8; 10_000_000]),
        ("receipts/damaged.blob", vec![0u8; 200]),
        ("receipts/real.blob", receipt("downloaded_at")),
        ("import-receipts/large.blob", vec![0u8; 10_000_000]),
        ("import-receipts/real.blob", receipt("imported_at")),
    ] {
        std::fs::write(&path, contents).unwrap();
        let remote_path = format!("{folder}/{remote_path}");
        cloud.upload_blob(&path, &remote_path).await.unwrap();
    }

    let shares = check_share_receipts(vault_of(&app)).await.unwrap();

    assert_eq!(shares.len(), 1);
    assert!(shares[0].receipt_received_at.is_some());
    assert!(shares[0].import_receipt_received_at.is_some());
    assert!(cloud.largest_download() < 10_000);
    app.state::<AppState>().session_manager.lock().await;
}

/// The sizes come from the sender, and decide how much memory is used. So they are checked before
/// anything is fetched.
#[tokio::test(flavor = "multi_thread")]
async fn test_received_file_with_wrong_sizes_is_refused_before_it_is_fetched() {
    let contents = contents_of_several_chunks();
    let vault = VaultWithReceivedFile::new("report.txt", &contents).await;
    // Fetching something would now give another error.
    for chunk in vault.chunks_in_cloud().await {
        vault.cloud.delete_for_good(&chunk).await.unwrap();
    }
    let refused = IpcError::InvalidInput("Share package is malformed".into());

    for (chunk_size, file_size, why) in [
        (0, contents.len(), "chunks can't be empty"),
        (1, contents.len(), "chunks can't be this small"),
        (
            u32::MAX as usize,
            contents.len(),
            "chunks can't be this big",
        ),
        (
            TEST_CHUNK_SIZE_BYTES as usize,
            1,
            "there are too many chunks",
        ),
        (
            TEST_CHUNK_SIZE_BYTES as usize,
            contents.len() * 2,
            "there are too few chunks",
        ),
    ] {
        vault
            .change_share(&format!(
                "chunk_size = {chunk_size}, \
                 cloud_endpoint = json_set(cloud_endpoint, '$._file_size', {file_size})"
            ))
            .await;
        assert_refused(&vault, &refused, why).await;
    }
    vault.finish().await;
}

/// Verifies that an expired share can't be opened or saved, and that a large file can only be saved.
#[tokio::test(flavor = "multi_thread")]
async fn test_expired_and_large_received_files_are_refused() {
    let vault = VaultWithReceivedFile::new("report.txt", b"the shared file").await;

    let too_large = 50 * 1024 * 1024 + 1;
    vault
        .change_share(&format!(
            "cloud_endpoint = json_set(cloud_endpoint, '$._file_size', {too_large})"
        ))
        .await;
    let opened = vault.preview().await;
    assert!(
        matches!(&opened, Err(IpcError::InvalidInput(message)) if message.contains("50 MiB")),
        "{opened:?}"
    );

    vault.change_share("expires_at = 1").await;
    let expired =
        IpcError::InvalidInput("Share has expired — contact sender for renewed access".into());
    assert_refused(&vault, &expired, "it has expired").await;
    vault.finish().await;
}

/// Decrypting a large file and sending the receipt can take minutes. "Pull latest" can't replace the database
/// as long as something has it open, so only the download may use it.
#[tokio::test(flavor = "multi_thread")]
async fn test_save_received_file_releases_the_database_after_the_download() {
    let vault = VaultWithReceivedFile::new("report.txt", b"the shared file").await;
    let state = vault.app.state::<AppState>();
    let store = state.session_manager.get_metadata_store().await.unwrap();
    let users_before = Arc::strong_count(&store);
    let users_at_each_step = Arc::new(std::sync::Mutex::new(Vec::new()));
    let progress = Channel::new({
        let users_at_each_step = users_at_each_step.clone();
        let store = Arc::downgrade(&store);
        move |message| {
            // The first is sent when the file is downloaded, and the second just before the receipt.
            for step in ["Decrypting file", "Sending the receipt"] {
                if format!("{message:?}").contains(step) {
                    let users = store.strong_count();
                    users_at_each_step.lock().unwrap().push((step, users));
                }
            }
            Ok(())
        }
    });

    let directory = temp_dir();
    let destination = directory.path().join("report.txt");
    download_received_share(
        vault.share_id.clone(),
        destination.to_str().unwrap().to_owned(),
        progress,
        vault_of(&vault.app),
        vault.app.state(),
    )
    .await
    .expect("the file must be saved");

    assert_eq!(
        *users_at_each_step.lock().unwrap(),
        [
            ("Decrypting file", users_before),
            ("Sending the receipt", users_before)
        ]
    );
    drop(store);
    vault.finish().await;
}
