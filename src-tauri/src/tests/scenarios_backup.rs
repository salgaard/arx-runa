//! Scenario tests: backup pipeline (Use Case 1 — Zero-Knowledge Personal Backup).
//!
//! Tests the full encrypt → stage → upload → download → decrypt round trip,
//! and that EXIF metadata is stripped before chunks leave the client.

use std::collections::HashSet;

use uuid::Uuid;

use crate::auth::ceremonies::test_support::*;
use crate::crypto::{FileId, KeyEncryptionKey, WrappedFileKey, unwrap_file_key};
use crate::storage::pipeline::test_images::{
    camera_exif, jfif_segment, jpeg_segment, jpeg_with_segments, png_chunk, png_with_chunks,
    rotation_only_exif,
};
use crate::storage::{
    MetadataStore, SqlCipherMetadataStore, decrypt_file, download_file_to_memory, upload_file,
};

// ---------------------------------------------------------------------------
// Filesystem monitoring helper
// ---------------------------------------------------------------------------

/// Captures a snapshot of all files in a directory and can assert that no
/// non-`.blob` files were added after the snapshot.
struct FileSystemMonitor {
    dir: std::path::PathBuf,
    baseline: HashSet<std::path::PathBuf>,
}

impl FileSystemMonitor {
    /// Record the current set of files under `dir` (non-recursive).
    fn new(dir: &std::path::Path) -> Self {
        let baseline = Self::list_files(dir);
        Self {
            dir: dir.to_owned(),
            baseline,
        }
    }

    fn list_files(dir: &std::path::Path) -> HashSet<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Assert that no files with a non-`.blob` extension were added since snapshot.
    fn assert_no_new_non_blob_files(&self) {
        let current = Self::list_files(&self.dir);
        let new_files: Vec<_> = current
            .difference(&self.baseline)
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|ext| ext != "blob")
                    .unwrap_or(true)
            })
            .collect();
        assert!(
            new_files.is_empty(),
            "Zero-Trace violation: non-blob files appeared in staging dir:\n  {}",
            new_files
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n  "),
        );
    }

    /// Assert that no NEW files matching a pattern appeared since the snapshot.
    fn assert_no_files_matching(&self, pattern: &str) {
        let current = Self::list_files(&self.dir);
        let matches: Vec<_> = current
            .difference(&self.baseline)
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.contains(pattern))
                    .unwrap_or(false)
            })
            .collect();
        assert!(
            matches.is_empty(),
            "Zero-Trace violation: files matching `{}` found in dir:\n  {}",
            pattern,
            matches
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n  "),
        );
    }
}

// ---------------------------------------------------------------------------
// UC1: encrypt → stage → decrypt round trip
// ---------------------------------------------------------------------------

/// Full round trip: upload a small file, decrypt from the staged blobs, bytes match exactly.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_encrypt_decrypt_round_trip_bytes_identical() {
    let _lock = ceremony_lock().await;
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open with derived sqlcipher key");
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);
    let staging_dir = temp_dir();

    let source_bytes: &[u8] = b"hello arx runa round trip test";
    let source_temp = temp_dir();
    let source_path = source_temp.path().join("input.bin");
    tokio::fs::write(&source_path, source_bytes)
        .await
        .expect("source file must be writable");

    let node_id = Uuid::new_v4();
    let node = upload_file(
        &source_path,
        node_id,
        None,
        "input.bin",
        1_700_000_000,
        1_700_000_000,
        &store,
        &kek,
        staging_dir.path(),
        None,
    )
    .await
    .expect("upload_file must succeed")
    .node;

    let wrapped_bytes = node
        .file_key_wrapped
        .expect("uploaded file node must carry a wrapped file key");
    let file_key = unwrap_file_key(
        &WrappedFileKey::new(wrapped_bytes),
        &FileId::from_uuid(node_id),
        &kek,
    )
    .expect("file key must unwrap with the same KEK used at upload");

    let chunks = store
        .get_chunks(node_id)
        .await
        .expect("chunks must be queryable after upload");

    let dest_temp = temp_dir();
    let dest_path = dest_temp.path().join("output.bin");
    decrypt_file(
        &dest_path,
        node_id,
        &file_key,
        source_bytes.len() as u64,
        &chunks,
        staging_dir.path(),
        &store,
        None,
    )
    .await
    .expect("decrypt_file must succeed");

    let result = tokio::fs::read(&dest_path)
        .await
        .expect("decrypted output must be readable");
    assert_eq!(
        result, source_bytes,
        "decrypted bytes must be identical to original"
    );
}

// ---------------------------------------------------------------------------
// UC1: EXIF stripping before staging
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Zero-Trace: filesystem monitoring
// ---------------------------------------------------------------------------

/// Verifies that uploading and then downloading to memory leaves only encrypted
/// `.blob` files in the staging directory — no plaintext files of any kind.
#[tokio::test(flavor = "multi_thread")]
async fn test_no_plaintext_file_in_staging_after_upload_and_download_to_memory() {
    let _lock = ceremony_lock().await;
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);
    let staging_dir = temp_dir();

    let source_bytes: &[u8] = b"zero trace filesystem test payload";
    let source_temp = temp_dir();
    let source_path = source_temp.path().join("input.bin");
    tokio::fs::write(&source_path, source_bytes)
        .await
        .expect("source must be writable");

    // Snapshot staging dir before upload.
    let monitor = FileSystemMonitor::new(staging_dir.path());

    let node_id = Uuid::new_v4();
    upload_file(
        &source_path,
        node_id,
        None,
        "input.bin",
        1_700_000_000,
        1_700_000_000,
        &store,
        &kek,
        staging_dir.path(),
        None,
    )
    .await
    .expect("upload_file must succeed");

    // After upload, only .blob files should have appeared.
    monitor.assert_no_new_non_blob_files();

    // Download to memory — no additional files should appear in staging.
    let result = download_file_to_memory(node_id, &store, &kek, staging_dir.path(), None)
        .await
        .expect("download_file_to_memory must succeed");

    monitor.assert_no_new_non_blob_files();
    assert_eq!(
        result.as_slice(),
        source_bytes,
        "in-memory decryption must recover original bytes"
    );
}

/// Verifies that a failed decrypt (tampered blob) does not leave any
/// `.arx-runa-decrypt-*.tmp` files behind in the destination directory.
#[tokio::test(flavor = "multi_thread")]
async fn test_atomic_temp_file_not_left_on_decrypt_error() {
    let _lock = ceremony_lock().await;
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);
    let staging_dir = temp_dir();

    let source_bytes = vec![0xABu8; 1024];
    let source_temp = temp_dir();
    let source_path = source_temp.path().join("source.bin");
    tokio::fs::write(&source_path, &source_bytes)
        .await
        .expect("source must be writable");

    let node_id = Uuid::new_v4();
    let node = upload_file(
        &source_path,
        node_id,
        None,
        "source.bin",
        1_700_000_000,
        1_700_000_000,
        &store,
        &kek,
        staging_dir.path(),
        None,
    )
    .await
    .expect("upload_file must succeed")
    .node;

    // Tamper with the first blob to force a checksum mismatch.
    let wrapped_bytes = node.file_key_wrapped.expect("node must carry wrapped key");
    let file_key = unwrap_file_key(
        &WrappedFileKey::new(wrapped_bytes),
        &FileId::from_uuid(node_id),
        &kek,
    )
    .expect("key must unwrap");
    let chunks = store
        .get_chunks(node_id)
        .await
        .expect("chunks must be queryable");
    let blob_path = staging_dir
        .path()
        .join(format!("{}.blob", chunks[0].blob_name));
    let mut blob_bytes = tokio::fs::read(&blob_path)
        .await
        .expect("blob must be readable");
    blob_bytes[0] ^= 0xFF;
    tokio::fs::write(&blob_path, &blob_bytes)
        .await
        .expect("tampered blob must be writable");

    let dest_temp = temp_dir();
    let dest_path = dest_temp.path().join("output.bin");
    let monitor = FileSystemMonitor::new(dest_temp.path());

    // Decrypt must fail due to checksum mismatch.
    let result = decrypt_file(
        &dest_path,
        node_id,
        &file_key,
        source_bytes.len() as u64,
        &chunks,
        staging_dir.path(),
        &store,
        None,
    )
    .await;

    assert!(result.is_err(), "decrypt must fail on tampered blob");

    // No .tmp files must remain in the destination directory.
    monitor.assert_no_files_matching(".tmp");
}

/// Verifies that `download_file_to_memory` does not create any files in
/// `std::env::temp_dir()` with "arx-runa" in their name.
///
/// This guards against reintroduction of the `tempfile::tempdir()` pattern
/// that was removed from `get_file_content`.
#[tokio::test(flavor = "multi_thread")]
async fn test_download_to_memory_leaves_no_os_temp_files() {
    let _lock = ceremony_lock().await;
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);
    let staging_dir = temp_dir();

    let source_bytes: &[u8] = b"os temp dir zero trace check";
    let source_temp = temp_dir();
    let source_path = source_temp.path().join("input.bin");
    tokio::fs::write(&source_path, source_bytes)
        .await
        .expect("source must be writable");

    let node_id = Uuid::new_v4();
    upload_file(
        &source_path,
        node_id,
        None,
        "input.bin",
        1_700_000_000,
        1_700_000_000,
        &store,
        &kek,
        staging_dir.path(),
        None,
    )
    .await
    .expect("upload must succeed");

    // Snapshot OS temp dir before decrypt.
    let os_temp = std::env::temp_dir();
    let os_monitor = FileSystemMonitor::new(&os_temp);

    download_file_to_memory(node_id, &store, &kek, staging_dir.path(), None)
        .await
        .expect("download_to_memory must succeed");

    // No arx-runa files must appear in OS temp dir.
    os_monitor.assert_no_files_matching("arx-runa");
}

// ---------------------------------------------------------------------------
// UC1: EXIF stripping before staging
// ---------------------------------------------------------------------------

/// Uploads a photo to a new vault and returns what a download gives back.
async fn upload_and_download_photo(name: &str, photo: &[u8]) -> Vec<u8> {
    let _lock = ceremony_lock().await;
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);
    let staging_dir = temp_dir();
    let source_temp = temp_dir();
    let source_path = source_temp.path().join(name);
    tokio::fs::write(&source_path, photo)
        .await
        .expect("source must be writable");

    let node_id = Uuid::new_v4();
    upload_file(
        &source_path,
        node_id,
        None,
        name,
        1_700_000_000,
        1_700_000_000,
        &store,
        &kek,
        staging_dir.path(),
        None,
    )
    .await
    .expect("upload must succeed");

    download_file_to_memory(node_id, &store, &kek, staging_dir.path(), None)
        .await
        .expect("download must succeed")
        .to_vec()
}

/// A location block is gone after the round trip, and everything else is still there.
#[tokio::test(flavor = "multi_thread")]
async fn test_photo_upload_removes_location_block() {
    let location = jpeg_segment(0xE1, b"Exif\0\0location");
    let photo = jpeg_with_segments(&[jfif_segment(), location]);

    let downloaded = upload_and_download_photo("photo.jpg", &photo).await;

    assert_eq!(downloaded, jpeg_with_segments(&[jfif_segment()]));
}

/// A photo keeps its rotation and its colour profile, but not where it was taken.
#[tokio::test(flavor = "multi_thread")]
async fn test_photo_upload_keeps_rotation_and_colour_profile_without_location() {
    let jpeg_exif = |exif: Vec<u8>| jpeg_segment(0xE1, &[b"Exif\0\0".to_vec(), exif].concat());
    let jpeg_profile = jpeg_segment(0xE2, b"ICC_PROFILE\0\x01\x01profile");
    let png_profile = png_chunk(b"iCCP", b"profile");

    for (name, photo, expected) in [
        (
            "photo.jpg",
            jpeg_with_segments(&[jpeg_exif(camera_exif(6, true)), jpeg_profile.clone()]),
            jpeg_with_segments(&[jpeg_exif(rotation_only_exif(6)), jpeg_profile]),
        ),
        (
            "photo.png",
            png_with_chunks(&[
                png_profile.clone(),
                png_chunk(b"eXIf", &camera_exif(6, true)),
            ]),
            png_with_chunks(&[png_profile, png_chunk(b"eXIf", &rotation_only_exif(6))]),
        ),
    ] {
        let downloaded = upload_and_download_photo(name, &photo).await;

        assert_eq!(downloaded, expected, "{name}");
    }
}

/// The JPEG format allows extra `FF` bytes before a marker. They must not cost the picture.
#[tokio::test(flavor = "multi_thread")]
async fn test_photo_upload_with_fill_bytes_keeps_picture() {
    let location = jpeg_segment(0xE1, b"Exif\0\0location");
    let photo = jpeg_with_segments(&[
        vec![0xFF],
        jfif_segment(),
        vec![0xFF, 0xFF, 0xFF],
        location,
        vec![0xFF],
    ]);

    let downloaded = upload_and_download_photo("photo.jpg", &photo).await;

    assert_eq!(downloaded, jpeg_with_segments(&[jfif_segment()]));
}

/// Damaged photos come back exactly as they were uploaded.
#[tokio::test(flavor = "multi_thread")]
async fn test_photo_upload_of_damaged_file_returns_original_bytes() {
    let mut block_too_long = jpeg_with_segments(&[jfif_segment(), vec![0xFF, 0xE1, 0xFF, 0xFF]]);
    block_too_long.extend_from_slice(&[0x55; 5000]);
    let cut_short_jpeg = jpeg_with_segments(&[jfif_segment(), jpeg_segment(0xE1, &[0x55; 5000])]);
    let cut_short_png = png_with_chunks(&[png_chunk(b"tIME", &[0x55; 5000])]);

    for (name, photo) in [
        ("block-too-long.jpg", &block_too_long[..]),
        ("cut-short.jpg", &cut_short_jpeg[..3000]),
        ("cut-short.png", &cut_short_png[..3000]),
    ] {
        let downloaded = upload_and_download_photo(name, photo).await;

        assert!(
            downloaded == photo,
            "{name}: uploaded {} bytes and got {} other bytes back",
            photo.len(),
            downloaded.len()
        );
    }
}

// ---------------------------------------------------------------------------
// sync_to_destination: per-destination backup logic
// ---------------------------------------------------------------------------

mod sync_to_destination_tests {
    use std::collections::HashSet;

    use tauri::ipc::Channel;
    use uuid::Uuid;

    use crate::auth::ceremonies::test_support::*;
    use crate::crypto::{ManifestKey, SqlcipherKey};
    use crate::storage::SqlCipherMetadataStore;
    use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport};
    use crate::storage::cloud::{
        CloudTransport, CloudTransportError, VAULT_HEADER_BLOB_NAME, read_cloud_vault_id,
        upload_vault_header,
    };
    use crate::ui::sync_commands::{copy_vault_to_new_primary, sync_to_destination};
    use crate::ui::types::SyncProgressUpdate;

    const DEST_ID: &str = "test-backup-dest";

    fn noop_progress() -> Channel<SyncProgressUpdate> {
        Channel::new(|_| Ok(()))
    }

    struct Ctx {
        vault: TierOneVault,
        store: SqlCipherMetadataStore,
        sqlcipher_key: SqlcipherKey,
        manifest_key: ManifestKey,
        staging: tempfile::TempDir,
        mirror_tmp: tempfile::TempDir,
    }

    async fn setup() -> Ctx {
        let vault = create_tier_one_vault().await;
        let derived = derive_vault_keys_tier_one(&vault);
        let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
        let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
        let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
            .await
            .expect("store must open");
        Ctx {
            vault,
            store,
            sqlcipher_key,
            manifest_key,
            staging: temp_dir(),
            mirror_tmp: temp_dir(),
        }
    }

    /// Pending blob present in staging dir → upload succeeds, counts.uploaded = 1,
    /// pending record cleared, blob reachable on dest transport.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_pending_blob_upload_succeeds_records_cleared() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let blob_name = Uuid::new_v4().to_string();
        tokio::fs::write(
            ctx.staging.path().join(format!("{blob_name}.blob")),
            b"encrypted blob payload",
        )
        .await
        .unwrap();

        let mut all_blobs = HashSet::new();
        all_blobs.insert(blob_name.clone());
        ctx.store
            .bulk_insert_pending_backup(std::slice::from_ref(&blob_name), DEST_ID)
            .await
            .unwrap();

        let dest = MockCloudTransport::new();
        let primary = MockCloudTransport::new();

        let counts = sync_to_destination(
            DEST_ID,
            std::slice::from_ref(&blob_name),
            &all_blobs,
            &dest,
            &primary,
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            false,
            &noop_progress(),
        )
        .await
        .expect("sync_to_destination must succeed");

        assert_eq!(counts.uploaded, 1, "one blob must be reported uploaded");
        assert_eq!(counts.failed, 0, "no failures expected");

        assert!(
            ctx.store
                .list_pending_backups(DEST_ID)
                .await
                .unwrap()
                .is_empty(),
            "pending record must be cleared on success"
        );

        let verify = ctx.mirror_tmp.path().join("verify.bin");
        dest.download_blob(&format!("vault/{blob_name}.blob"), &verify)
            .await
            .expect("uploaded blob must be reachable on dest transport");
    }

    /// A mirror deletes blobs that aren't in this vault, so a folder that holds another
    /// vault must be left exactly as it is.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_leaves_another_vaults_folder_alone() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let dest = MockCloudTransport::new();
        let mut other_header = ctx.vault.header.clone();
        other_header.vault_id = Uuid::new_v4().to_string();
        upload_vault_header(&other_header, &dest, ctx.staging.path())
            .await
            .unwrap();
        let local_blob = ctx.staging.path().join("other.blob");
        tokio::fs::write(&local_blob, b"another vault")
            .await
            .unwrap();
        let other_blob = format!("vault/{}.blob", Uuid::new_v4());
        dest.upload_blob(&local_blob, &other_blob).await.unwrap();

        let result = sync_to_destination(
            DEST_ID,
            &[],
            &HashSet::new(),
            &dest,
            &MockCloudTransport::new(),
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            true,
            &noop_progress(),
        )
        .await;

        assert!(result.is_err(), "the backup must be refused");
        assert_eq!(
            dest.list_blobs("vault/").await.unwrap(),
            [other_blob],
            "the other vault's files must still be there"
        );
        assert_eq!(
            read_cloud_vault_id(&dest, ctx.staging.path())
                .await
                .unwrap(),
            Some(other_header.vault_id),
            "the other vault's header must still be there"
        );
    }

    /// Moving a vault writes a manifest and a header, so a folder that holds another vault
    /// must be refused before anything is written.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_moving_a_vault_leaves_another_vaults_folder_alone() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let new_primary = MockCloudTransport::new();
        let mut other_header = ctx.vault.header.clone();
        other_header.vault_id = Uuid::new_v4().to_string();
        upload_vault_header(&other_header, &new_primary, ctx.staging.path())
            .await
            .unwrap();

        let blob_name = Uuid::new_v4().to_string();
        let staged_blob = ctx.staging.path().join(format!("{blob_name}.blob"));
        tokio::fs::write(&staged_blob, b"encrypted blob payload")
            .await
            .unwrap();
        let manifest_key_bytes = ctx.manifest_key.with_exposed(|bytes| *bytes);
        let empty_folder = MockCloudTransport::new();
        let progress = Channel::new(|_| Ok(()));
        let move_to = |folder: MockCloudTransport| {
            let (ctx, blob_name, progress) = (&ctx, &blob_name, &progress);
            async move {
                copy_vault_to_new_primary(
                    &MockCloudTransport::new(),
                    &folder,
                    std::slice::from_ref(blob_name),
                    &ctx.vault.vault_db_path,
                    &ctx.sqlcipher_key,
                    &manifest_key_bytes,
                    &ctx.vault.vault_id,
                    &ctx.vault.header,
                    ctx.staging.path(),
                    progress,
                )
                .await
            }
        };

        let result = move_to(new_primary.clone()).await;
        assert!(result.is_err(), "the move must be refused");
        assert_eq!(
            new_primary.list_blobs("").await.unwrap(),
            [VAULT_HEADER_BLOB_NAME],
            "nothing may be added to the other vault's folder"
        );
        assert_eq!(
            read_cloud_vault_id(&new_primary, ctx.staging.path())
                .await
                .unwrap(),
            Some(other_header.vault_id),
            "the other vault's header must still be there"
        );

        move_to(empty_folder.clone())
            .await
            .expect("moving to an empty folder must work");
        assert_eq!(
            empty_folder.list_blobs("").await.unwrap().len(),
            3,
            "the blob, the manifest and the header must be in the new folder"
        );
    }

    /// If the folder can't be checked, it may hold another vault. Then nothing in it is
    /// replaced or deleted.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_replaces_nothing_in_a_folder_it_cannot_check() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let dest = MockCloudTransport::new();
        let local_blob = ctx.staging.path().join("other.blob");
        tokio::fs::write(&local_blob, b"unknown vault")
            .await
            .unwrap();
        let unknown_blob = format!("vault/{}.blob", Uuid::new_v4());
        dest.upload_blob(&local_blob, &unknown_blob).await.unwrap();
        dest.inject_failure(VAULT_HEADER_BLOB_NAME, CloudTransportErrorKind::Timeout)
            .await;

        sync_to_destination(
            DEST_ID,
            &[],
            &HashSet::new(),
            &dest,
            &MockCloudTransport::new(),
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            true,
            &noop_progress(),
        )
        .await
        .expect("the next backup tries again, so this is no error");

        assert_eq!(dest.list_blobs("").await.unwrap(), [unknown_blob]);
    }

    /// Blob in pending queue but absent from all_blob_names (orphan) → records cleared,
    /// no upload attempted, counts all zero.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_orphan_blob_records_cleared_no_upload() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let orphan = Uuid::new_v4().to_string();
        ctx.store
            .bulk_insert_pending_backup(std::slice::from_ref(&orphan), DEST_ID)
            .await
            .unwrap();

        let dest = MockCloudTransport::new();
        let primary = MockCloudTransport::new();

        let counts = sync_to_destination(
            DEST_ID,
            std::slice::from_ref(&orphan),
            &HashSet::new(),
            &dest,
            &primary,
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            false,
            &noop_progress(),
        )
        .await
        .expect("sync_to_destination must succeed");

        assert_eq!(counts.uploaded, 0, "orphan must not be uploaded");
        assert_eq!(counts.failed, 0, "orphan must not increment failures");

        assert!(
            ctx.store
                .list_pending_backups(DEST_ID)
                .await
                .unwrap()
                .is_empty(),
            "orphan pending record must be cleared"
        );

        let verify = ctx.staging.path().join("verify.bin");
        let result = dest
            .download_blob(&format!("vault/{orphan}.blob"), &verify)
            .await;
        assert!(
            matches!(result, Err(CloudTransportError::NotFound)),
            "orphan must not have been uploaded to dest transport"
        );
    }

    /// Blob in all_blob_names and pending queue but absent from both staging dir and primary
    /// cloud → records cleared (blob is considered resolved), no failure increment.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_blob_absent_from_primary_records_cleared_no_failure() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let blob_name = Uuid::new_v4().to_string();
        let mut all_blobs = HashSet::new();
        all_blobs.insert(blob_name.clone());
        ctx.store
            .bulk_insert_pending_backup(std::slice::from_ref(&blob_name), DEST_ID)
            .await
            .unwrap();

        // primary has no blobs — download returns NotFound
        let dest = MockCloudTransport::new();
        let primary = MockCloudTransport::new();

        let counts = sync_to_destination(
            DEST_ID,
            std::slice::from_ref(&blob_name),
            &all_blobs,
            &dest,
            &primary,
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            false,
            &noop_progress(),
        )
        .await
        .expect("sync_to_destination must succeed");

        assert_eq!(counts.uploaded, 0);
        assert_eq!(
            counts.failed, 0,
            "absent-from-primary blob must not increment failures"
        );

        assert!(
            ctx.store
                .list_pending_backups(DEST_ID)
                .await
                .unwrap()
                .is_empty(),
            "pending record must be cleared when blob is absent from primary"
        );
    }

    /// Upload to dest transport fails → record_backup_failure called, counts.failed = 1,
    /// pending record NOT cleared.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_upload_failure_records_failure_and_increments_failed() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let blob_name = Uuid::new_v4().to_string();
        tokio::fs::write(
            ctx.staging.path().join(format!("{blob_name}.blob")),
            b"encrypted blob payload",
        )
        .await
        .unwrap();

        let mut all_blobs = HashSet::new();
        all_blobs.insert(blob_name.clone());
        ctx.store
            .bulk_insert_pending_backup(std::slice::from_ref(&blob_name), DEST_ID)
            .await
            .unwrap();

        let dest = MockCloudTransport::new();
        dest.inject_failure(
            &format!("vault/{blob_name}.blob"),
            CloudTransportErrorKind::Other("simulated upload failure".to_string()),
        )
        .await;
        let primary = MockCloudTransport::new();

        let counts = sync_to_destination(
            DEST_ID,
            std::slice::from_ref(&blob_name),
            &all_blobs,
            &dest,
            &primary,
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            false,
            &noop_progress(),
        )
        .await
        .expect("sync_to_destination must succeed despite upload failure");

        assert_eq!(
            counts.uploaded, 0,
            "failed blob must not increment uploaded"
        );
        assert_eq!(
            counts.failed, 1,
            "failed upload must increment failed count"
        );

        let failure_counts = ctx.store.get_backup_failure_counts().await.unwrap();
        assert_eq!(
            failure_counts,
            vec![(DEST_ID.to_string(), 1)],
            "record_backup_failure must have been called exactly once"
        );
    }

    /// Mirror mode: orphan UUID-v4 blob on dest is deleted; legitimate blob is kept;
    /// non-UUID-v4 blob name is skipped (not deleted).
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_mirror_mode_deletes_orphan_skips_non_uuid_v4() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let legitimate = Uuid::new_v4().to_string();
        let orphan = Uuid::new_v4().to_string();
        let non_uuid = "not-a-uuid";

        let fake_blob = ctx.staging.path().join("fake.bin");
        tokio::fs::write(&fake_blob, b"x").await.unwrap();

        let dest = MockCloudTransport::new();
        dest.upload_blob(&fake_blob, &format!("vault/{legitimate}.blob"))
            .await
            .unwrap();
        dest.upload_blob(&fake_blob, &format!("vault/{orphan}.blob"))
            .await
            .unwrap();
        dest.upload_blob(&fake_blob, &format!("vault/{non_uuid}.blob"))
            .await
            .unwrap();

        let mut all_blobs = HashSet::new();
        all_blobs.insert(legitimate.clone());

        let primary = MockCloudTransport::new();

        let counts = sync_to_destination(
            DEST_ID,
            &[],
            &all_blobs,
            &dest,
            &primary,
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            true,
            &noop_progress(),
        )
        .await
        .expect("sync_to_destination in mirror mode must succeed");

        assert_eq!(
            counts.deleted, 1,
            "exactly one orphan UUID-v4 blob must be deleted"
        );

        let verify = ctx.mirror_tmp.path().join("verify.bin");

        let result = dest
            .download_blob(&format!("vault/{orphan}.blob"), &verify)
            .await;
        assert!(
            matches!(result, Err(CloudTransportError::NotFound)),
            "orphan blob must have been deleted from dest transport"
        );

        dest.download_blob(&format!("vault/{legitimate}.blob"), &verify)
            .await
            .expect("legitimate blob must remain after mirror mode");

        dest.download_blob(&format!("vault/{non_uuid}.blob"), &verify)
            .await
            .expect("non-UUID-v4 blob must be skipped (not deleted) by mirror mode");
    }

    /// Empty pending list with mirror_mode = false → returns all-zero counts, no panic.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_sync_to_destination_empty_pending_returns_zero_counts() {
        let _lock = ceremony_lock().await;
        let ctx = setup().await;

        let dest = MockCloudTransport::new();
        let primary = MockCloudTransport::new();

        let counts = sync_to_destination(
            DEST_ID,
            &[],
            &HashSet::new(),
            &dest,
            &primary,
            &ctx.store,
            &ctx.vault.vault_db_path,
            &ctx.sqlcipher_key,
            &ctx.manifest_key,
            &ctx.vault.vault_id,
            &ctx.vault.header,
            ctx.staging.path(),
            ctx.mirror_tmp.path(),
            false,
            &noop_progress(),
        )
        .await
        .expect("sync_to_destination with empty pending must succeed");

        assert_eq!(counts.uploaded, 0);
        assert_eq!(counts.failed, 0);
        assert_eq!(counts.deleted, 0);
    }
}
