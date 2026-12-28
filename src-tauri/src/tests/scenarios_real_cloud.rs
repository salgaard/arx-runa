//! Scenario tests: real cloud transport (P6 — Backblaze B2, Google Drive and OneDrive).
//!
//! They need logins, so a normal run shows them as "ignored". Started with `--ignored`, they
//! fail if a login is missing. `docs/guides/development.md` describes how to set the logins.
//! Each test run uses a unique path prefix inside the cloud folder so
//! concurrent runs never collide, and blobs are deleted before assertions so
//! the folder stays clean even when a test fails.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;

use uuid::Uuid;

use crate::auth::Tier;
use crate::auth::ceremonies::test_support::*;
use crate::crypto::{
    FileId, KeyEncryptionKey, ManifestKey, SqlcipherKey, WrappedFileKey, unwrap_file_key,
};
use crate::storage::cloud::rclone_subprocess::run_rclone;
use crate::storage::cloud::{
    CloudTransport, CloudTransportError, MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME,
};
use crate::storage::{
    BackupSyncMode, CloudEndpoint, DestinationSessionPublic, DestinationType, MetadataStore,
    RcloneTransport, SqlCipherMetadataStore, SyncConfig, decrypt_file, push_vault, upload_file,
};
use crate::tests::scenarios_key_change::change_test_password;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct B2TestConfig {
    key_id: String,
    app_key: String,
    bucket: String,
}

/// Reads one part of a login from the environment, without any whitespace.
///
/// Panics with the name of the variable if it is missing or empty, and never shows a value.
fn login_variable(name: &str) -> String {
    let value: String = std::env::var(name)
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    assert!(
        !value.is_empty(),
        "{name} isn't set or is empty, see docs/guides/development.md"
    );
    value
}

fn b2_test_config() -> B2TestConfig {
    B2TestConfig {
        key_id: login_variable("ARX_TEST_B2_KEY_ID"),
        app_key: login_variable("ARX_TEST_B2_APP_KEY"),
        bucket: login_variable("ARX_TEST_B2_BUCKET"),
    }
}

/// Returns the bundled rclone sidecar binary path for the current target.
pub(crate) fn bundled_rclone() -> PathBuf {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return base.join("rclone-x86_64-pc-windows-msvc.exe");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return base.join("rclone-aarch64-apple-darwin");
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return base.join("rclone-x86_64-apple-darwin");
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return base.join("rclone-aarch64-unknown-linux-gnu");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return base.join("rclone-x86_64-unknown-linux-gnu");
    #[allow(unreachable_code)]
    base.join("rclone")
}

/// Returns the bundled rclone, or `None` where it isn't in `src-tauri/bin`. The CI has an empty file in its
/// place, which Linux may run without an error.
pub(crate) async fn bundled_rclone_if_present() -> Option<PathBuf> {
    let rclone = bundled_rclone();
    let timeout = std::time::Duration::from_secs(30);
    let version = run_rclone(&rclone, vec!["version".into()], timeout).await;
    let is_real = version.is_ok_and(|output| output.starts_with("rclone v"));
    is_real.then_some(rclone)
}

/// Returns the bundled rclone, and shows its version once per run, because the one on a
/// developer's computer can be newer than the one in the releases.
fn bundled_rclone_with_version_shown() -> PathBuf {
    static SHOW_VERSION: Once = Once::new();

    let rclone = bundled_rclone();
    let output = std::process::Command::new(&rclone)
        .arg("version")
        .output()
        .expect("rclone must be in src-tauri/bin, see docs/guides/development.md");
    let output = String::from_utf8_lossy(&output.stdout);
    let version = output.lines().next().unwrap_or_default();
    assert!(
        version.starts_with("rclone v"),
        "{} must be a real rclone, see docs/guides/development.md",
        rclone.display()
    );

    SHOW_VERSION.call_once(|| {
        // Not `eprintln!`: the output of a test that passes is hidden.
        let _ = writeln!(
            std::io::stderr(),
            "Testing with {version}. The releases use RCLONE_VERSION in .github/workflows/release.yml."
        );
    });
    rclone
}

fn b2_rclone_config_content(key_id: &str, app_key: &str) -> String {
    format!("[arxb2test]\ntype = b2\naccount = {key_id}\nkey = {app_key}\n")
}

fn build_b2_transport(
    config_path: &Path,
    bucket: &str,
    path_prefix: &str,
    key_id: &str,
    app_key: &str,
) -> RcloneTransport {
    std::fs::write(config_path, b2_rclone_config_content(key_id, app_key))
        .expect("rclone config must be writable");

    let destination = DestinationSessionPublic {
        destination_id: Uuid::new_v4().hyphenated().to_string(),
        label: "b2-scenario-test".to_owned(),
        destination_type: DestinationType::Cloud,
        rclone_remote_name: "arxb2test".to_owned(),
        bucket: bucket.to_owned(),
        path_prefix: path_prefix.to_owned(),
        is_primary: true,
        backup_mode: Some(BackupSyncMode::Mirror),
    };

    let endpoint = CloudEndpoint {
        provider: "b2".to_owned(),
        bucket: bucket.to_owned(),
        region: String::new(),
        endpoint: String::new(),
        path_prefix: path_prefix.to_owned(),
    };

    RcloneTransport::new(
        bundled_rclone_with_version_shown(),
        config_path.to_path_buf(),
        &endpoint,
        &destination,
        SyncConfig::default(),
    )
    .expect("B2 RcloneTransport must be created from valid config")
}

async fn cleanup_transport(transport: &RcloneTransport) {
    let blobs = transport.list_blobs("").await.unwrap_or_default();
    for blob in blobs {
        let _ = transport.delete_for_good(&blob).await;
    }
}

/// A blob and a list, as they are when the app deletes them.
const DELETED_BLOB: &str = "vault/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa.blob";
const DELETED_LIST: &str = "manifest/manifest-backup-0123456789abcdef.blob";

/// Asks rclone itself, because the app's own listing doesn't show what the provider keeps. Returns the
/// lines of its answer, sorted.
fn ask_rclone(config_path: &Path, arguments: &[&str]) -> Vec<String> {
    let output = std::process::Command::new(bundled_rclone())
        .arg("--config")
        .arg(config_path)
        .args(arguments)
        .output()
        .expect("rclone must run");
    assert!(output.status.success(), "rclone {arguments:?} must work");
    let output = String::from_utf8(output.stdout).expect("rclone writes UTF-8");
    let mut lines: Vec<String> = output.lines().map(str::to_owned).collect();
    lines.sort();
    lines
}

/// Uploads a small file with these contents.
async fn upload_text(transport: &RcloneTransport, remote_path: &str, contents: &str) {
    let directory = temp_dir();
    let path = directory.path().join("file");
    std::fs::write(&path, contents).unwrap();
    transport
        .upload_blob(&path, remote_path)
        .await
        .expect("upload must succeed");
}

/// Uploads a list twice and a blob once, and deletes them the way the app does.
async fn delete_a_list_and_a_blob(transport: &RcloneTransport) {
    upload_text(transport, DELETED_LIST, "with the first password").await;
    upload_text(transport, DELETED_LIST, "with the second password").await;
    upload_text(transport, DELETED_BLOB, "blob").await;
    transport.delete_for_good(DELETED_LIST).await.unwrap();
    transport.move_to_trash(DELETED_BLOB).await.unwrap();
}

/// Uploads a file with the size of a chunk. It must arrive with exactly that limit, and not with one byte less.
///
/// Only for the clouds that files can be shared from: there, the limit protects the receiver.
async fn download_with_a_limit(transport: &RcloneTransport) {
    let directory = temp_dir();
    let chunk = directory.path().join("chunk");
    let fetched = directory.path().join("fetched");
    let contents: Vec<u8> = (0..131_072 + 40).map(|index| (index / 7) as u8).collect();
    let size = contents.len() as u64;
    std::fs::write(&chunk, &contents).unwrap();
    let remote_path = "shared/chunk.blob";
    transport.upload_blob(&chunk, remote_path).await.unwrap();

    let too_large = transport
        .download_blob_up_to(remote_path, &fetched, size - 1)
        .await;
    let is_something_left = fetched.exists();
    let allowed = transport
        .download_blob_up_to(remote_path, &fetched, size)
        .await;
    let missing = directory.path().join("missing");
    let not_found = transport
        .download_blob_up_to("shared/missing.blob", &missing, size)
        .await;
    cleanup_transport(transport).await;

    assert!(
        matches!(not_found, Err(CloudTransportError::NotFound)),
        "{not_found:?}"
    );
    assert!(!missing.exists());
    assert!(
        matches!(too_large, Err(CloudTransportError::TooLarge)),
        "{too_large:?}"
    );
    assert!(!is_something_left);
    assert!(allowed.is_ok(), "{allowed:?}");
    assert!(std::fs::read(&fetched).unwrap() == contents);
}

// ---------------------------------------------------------------------------
// Google Drive helpers
// ---------------------------------------------------------------------------

struct GdriveTestConfig {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

fn gdrive_test_config() -> GdriveTestConfig {
    GdriveTestConfig {
        client_id: login_variable("ARX_TEST_GDRIVE_CLIENT_ID"),
        client_secret: login_variable("ARX_TEST_GDRIVE_CLIENT_SECRET"),
        refresh_token: login_variable("ARX_TEST_GDRIVE_REFRESH_TOKEN"),
    }
}

fn gdrive_rclone_config_content(credentials: &GdriveTestConfig) -> String {
    let GdriveTestConfig {
        client_id,
        client_secret,
        refresh_token,
    } = credentials;
    // Non-empty placeholder access_token with past expiry: rclone sees "expired token with
    // refresh_token" and uses the refresh path.  An empty access_token causes rclone to treat
    // the token as absent entirely, skipping the refresh and returning "no refresh token".
    let token_json = format!(
        r#"{{"access_token":"x","token_type":"Bearer","refresh_token":"{refresh_token}","expiry":"2000-01-01T00:00:00Z"}}"#
    );
    format!(
        "[arxdrivetest]\ntype = drive\nscope = drive\nclient_id = {client_id}\nclient_secret = {client_secret}\ntoken = {token_json}\n"
    )
}

fn build_gdrive_transport(
    config_path: &Path,
    path_prefix: &str,
    credentials: &GdriveTestConfig,
) -> RcloneTransport {
    std::fs::write(config_path, gdrive_rclone_config_content(credentials))
        .expect("rclone Drive config must be writable");

    // Google Drive has no bucket concept: empty bucket, path_prefix is the Drive folder.
    let destination = DestinationSessionPublic {
        destination_id: Uuid::new_v4().hyphenated().to_string(),
        label: "drive-scenario-test".to_owned(),
        destination_type: DestinationType::Cloud,
        rclone_remote_name: "arxdrivetest".to_owned(),
        bucket: String::new(),
        path_prefix: path_prefix.to_owned(),
        is_primary: true,
        backup_mode: Some(BackupSyncMode::Mirror),
    };

    let endpoint = CloudEndpoint {
        provider: "drive".to_owned(),
        bucket: String::new(),
        region: String::new(),
        endpoint: String::new(),
        path_prefix: path_prefix.to_owned(),
    };

    RcloneTransport::new(
        bundled_rclone_with_version_shown(),
        config_path.to_path_buf(),
        &endpoint,
        &destination,
        SyncConfig::default(),
    )
    .expect("Drive RcloneTransport must be created from valid config")
}

// ---------------------------------------------------------------------------
// OneDrive helpers
// ---------------------------------------------------------------------------

struct OneDriveTestConfig {
    refresh_token: String,
    drive_id: String,
}

fn onedrive_test_config() -> OneDriveTestConfig {
    OneDriveTestConfig {
        refresh_token: login_variable("ARX_TEST_ONEDRIVE_REFRESH_TOKEN"),
        drive_id: login_variable("ARX_TEST_ONEDRIVE_DRIVE_ID"),
    }
}

fn onedrive_rclone_config_content(refresh_token: &str, drive_id: &str) -> String {
    let token_json = format!(
        r#"{{"access_token":"x","token_type":"Bearer","refresh_token":"{refresh_token}","expiry":"2000-01-01T00:00:00Z"}}"#
    );
    format!(
        "[arxonedrivetest]\ntype = onedrive\ntoken = {token_json}\ndrive_id = {drive_id}\ndrive_type = personal\n"
    )
}

fn build_onedrive_transport(
    config_path: &Path,
    path_prefix: &str,
    refresh_token: &str,
    drive_id: &str,
) -> RcloneTransport {
    std::fs::write(
        config_path,
        onedrive_rclone_config_content(refresh_token, drive_id),
    )
    .expect("rclone OneDrive config must be writable");

    let destination = DestinationSessionPublic {
        destination_id: Uuid::new_v4().hyphenated().to_string(),
        label: "onedrive-scenario-test".to_owned(),
        destination_type: DestinationType::Cloud,
        rclone_remote_name: "arxonedrivetest".to_owned(),
        bucket: String::new(),
        path_prefix: path_prefix.to_owned(),
        is_primary: true,
        backup_mode: Some(BackupSyncMode::Mirror),
    };

    let endpoint = CloudEndpoint {
        provider: "onedrive".to_owned(),
        bucket: String::new(),
        region: String::new(),
        endpoint: String::new(),
        path_prefix: path_prefix.to_owned(),
    };

    RcloneTransport::new(
        bundled_rclone_with_version_shown(),
        config_path.to_path_buf(),
        &endpoint,
        &destination,
        SyncConfig::default(),
    )
    .expect("OneDrive RcloneTransport must be created from valid config")
}

// ---------------------------------------------------------------------------
// P6/B2: push_vault → manifest blob present in cloud
// ---------------------------------------------------------------------------

/// Pushes an empty vault to a real B2 bucket and verifies the manifest backup
/// blob is present, confirming end-to-end rclone ↔ B2 connectivity.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_b2_push_vault_manifest_blob_present_after_sync() {
    let creds = b2_test_config();
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);

    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let staging = temp_dir();

    let path_prefix = format!("ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_b2_transport(
        &config_path,
        &creds.bucket,
        &path_prefix,
        &creds.key_id,
        &creds.app_key,
    );

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &SyncConfig::default(),
        None,
    )
    .await
    .expect("push_vault to B2 must succeed");

    let blobs = transport
        .list_blobs("")
        .await
        .expect("list_blobs must succeed after push");

    cleanup_transport(&transport).await;

    assert!(
        blobs.contains(&MANIFEST_BACKUP_BLOB_NAME.to_owned()),
        "manifest backup blob must be present in B2 after push; listed blobs: {blobs:?}"
    );
}

// ---------------------------------------------------------------------------
// P6/B2: full round trip — bytes survive upload to cloud and download back
// ---------------------------------------------------------------------------

/// Uploads a file, pushes to real B2, downloads the encrypted chunk back, and
/// decrypts — asserting the recovered bytes are identical to the original.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_b2_backup_round_trip_bytes_survive_upload_and_download() {
    let creds = b2_test_config();
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);

    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let staging = temp_dir();
    let staging_pending = staging.path().join("pending");
    tokio::fs::create_dir_all(&staging_pending)
        .await
        .expect("staging/pending must be created");

    let path_prefix = format!("ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_b2_transport(
        &config_path,
        &creds.bucket,
        &path_prefix,
        &creds.key_id,
        &creds.app_key,
    );

    let source_bytes: &[u8] = b"b2 real cloud round trip test payload";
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
        &staging_pending,
        None,
    )
    .await
    .expect("upload_file must succeed")
    .node;

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &SyncConfig::default(),
        None,
    )
    .await
    .expect("push_vault to B2 must succeed");

    let chunks = store
        .get_chunks(node_id)
        .await
        .expect("chunks must be queryable after upload");

    // Download chunk blobs from B2 into a local staging dir for decryption.
    let dl_staging = temp_dir();
    let dl_pending = dl_staging.path().join("pending");
    tokio::fs::create_dir_all(&dl_pending)
        .await
        .expect("download pending dir must be created");
    for chunk in &chunks {
        let local = dl_pending.join(format!("{}.blob", chunk.blob_name));
        transport
            .download_blob(&format!("vault/{}.blob", chunk.blob_name), &local)
            .await
            .expect("download_blob from B2 must succeed");
    }

    let wrapped_bytes = node
        .file_key_wrapped
        .expect("uploaded node must carry a wrapped file key");
    let file_key = unwrap_file_key(
        &WrappedFileKey::new(wrapped_bytes),
        &FileId::from_uuid(node_id),
        &kek,
    )
    .expect("file key must unwrap with the same KEK used at upload");

    let dest_temp = temp_dir();
    let dest_path = dest_temp.path().join("output.bin");
    decrypt_file(
        &dest_path,
        node_id,
        &file_key,
        source_bytes.len() as u64,
        &chunks,
        dl_staging.path(),
        &store,
        None,
    )
    .await
    .expect("decrypt_file must succeed");

    let result = tokio::fs::read(&dest_path)
        .await
        .expect("decrypted output must be readable");

    cleanup_transport(&transport).await;

    assert_eq!(
        result, source_bytes,
        "decrypted bytes must be identical to the original after B2 round trip"
    );
}

// ---------------------------------------------------------------------------
// P6/B2: what is left of deleted and replaced files
// ---------------------------------------------------------------------------

/// A shared file must be fetched completely, but never more than the package says.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_b2_download_stops_at_the_limit() {
    let creds = b2_test_config();
    let path_prefix = format!("ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_b2_transport(
        &config_path,
        &creds.bucket,
        &path_prefix,
        &creds.key_id,
        &creds.app_key,
    );

    download_with_a_limit(&transport).await;
}

/// B2 brings the version before the newest one back if only that one is deleted.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_b2_deleted_list_is_gone_and_deleted_blob_can_be_brought_back() {
    let creds = b2_test_config();
    let path_prefix = format!("ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_b2_transport(
        &config_path,
        &creds.bucket,
        &path_prefix,
        &creds.key_id,
        &creds.app_key,
    );

    delete_a_list_and_a_blob(&transport).await;

    let visible = transport.list_blobs("").await.unwrap();
    let folder = format!("arxb2test:{}/{path_prefix}", creds.bucket);
    let all_versions = ["lsf", "-R", "--files-only", "--b2-versions", &folder];
    let kept = ask_rclone(&config_path, &all_versions);
    let again = transport.delete_for_good(DELETED_LIST).await;
    let removed_blob = transport.delete_for_good(DELETED_BLOB).await;
    let left = ask_rclone(&config_path, &all_versions);

    assert!(visible.is_empty(), "{visible:?}");
    let blob_name = DELETED_BLOB.strip_suffix(".blob").unwrap();
    assert_eq!(kept.len(), 1, "only the blob may be kept: {kept:?}");
    assert!(kept[0].starts_with(blob_name), "{kept:?}");
    for result in [again, removed_blob] {
        assert!(matches!(result, Err(CloudTransportError::NotFound)));
    }
    assert!(
        left.is_empty(),
        "the hidden blob must be gone too: {left:?}"
    );
}

/// After a real password change, only the new header and list are left. A list that an older version of the
/// app has only hidden goes too. A blob that was deleted just now stays, and so does a folder with a
/// similar name.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_b2_nothing_that_the_old_password_opens_is_left_after_a_password_change() {
    let creds = b2_test_config();
    let vault = create_vault_on_disk(Tier::One).await;
    let path_prefix = format!("ci-{}", Uuid::new_v4().simple());
    let other_prefix = format!("{path_prefix}-other");
    let config_temp = temp_dir();
    let [config_path, other_config_path] =
        ["vault.conf", "other.conf"].map(|name| config_temp.path().join(name));
    let [transport, other_folder] = [
        (&config_path, &path_prefix),
        (&other_config_path, &other_prefix),
    ]
    .map(|(config_path, path_prefix)| {
        build_b2_transport(
            config_path,
            &creds.bucket,
            path_prefix,
            &creds.key_id,
            &creds.app_key,
        )
    });
    let versions_in = |prefix: &str| {
        let folder = format!("arxb2test:{}/{prefix}", creds.bucket);
        ask_rclone(
            &config_path,
            &["lsf", "-R", "--files-only", "--b2-versions", &folder],
        )
    };
    for contents in ["first", "second"] {
        upload_text(&other_folder, VAULT_HEADER_BLOB_NAME, contents).await;
    }
    for path in [DELETED_BLOB, DELETED_LIST] {
        upload_text(&transport, path, path).await;
        transport.move_to_trash(path).await.unwrap();
    }
    let hidden = versions_in(&path_prefix);

    vault.sync_with(&transport).await.expect("sync must work");
    let is_in_cloud = change_test_password(&vault, &transport, None).await;

    let mut in_vault = versions_in(&path_prefix);
    let in_other_folder = versions_in(&other_prefix);
    cleanup_transport(&transport).await;
    let _ = transport.delete_for_good(DELETED_BLOB).await;
    cleanup_transport(&other_folder).await;

    assert!(is_in_cloud.expect("the password must be changed"));
    assert_eq!(hidden.len(), 2, "both must be there at first: {hidden:?}");
    let blob_name = DELETED_BLOB.strip_suffix(".blob").unwrap();
    let deleted_blob = in_vault.pop().expect("something must be there");
    assert!(deleted_blob.starts_with(blob_name), "{deleted_blob}");
    assert_eq!(
        in_vault,
        [MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME],
        "nothing older may be left"
    );
    assert_eq!(in_other_folder.len(), 2, "{in_other_folder:?}");
}

// ---------------------------------------------------------------------------
// P6/Drive: push_vault → manifest blob present in Drive
// ---------------------------------------------------------------------------

/// Pushes an empty vault to a real Google Drive folder and verifies the
/// manifest backup blob is present, confirming rclone ↔ Drive OAuth works.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_gdrive_push_vault_manifest_blob_present_after_sync() {
    let creds = gdrive_test_config();
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);

    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let staging = temp_dir();

    let path_prefix = format!("arx-runa-test/ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_gdrive_transport(&config_path, &path_prefix, &creds);

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &SyncConfig::default(),
        None,
    )
    .await
    .expect("push_vault to Google Drive must succeed");

    let blobs = transport
        .list_blobs("")
        .await
        .expect("list_blobs must succeed after Drive push");

    cleanup_transport(&transport).await;

    assert!(
        blobs.contains(&MANIFEST_BACKUP_BLOB_NAME.to_owned()),
        "manifest backup blob must be present in Drive after push; listed blobs: {blobs:?}"
    );
}

// ---------------------------------------------------------------------------
// P6/Drive: full round trip — bytes survive upload to Drive and download back
// ---------------------------------------------------------------------------

/// Uploads a file, pushes to real Google Drive, downloads the encrypted chunk
/// back, and decrypts — asserting the recovered bytes are identical.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_gdrive_backup_round_trip_bytes_survive_upload_and_download() {
    let creds = gdrive_test_config();
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);

    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let staging = temp_dir();
    let staging_pending = staging.path().join("pending");
    tokio::fs::create_dir_all(&staging_pending)
        .await
        .expect("staging/pending must be created");

    let path_prefix = format!("arx-runa-test/ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_gdrive_transport(&config_path, &path_prefix, &creds);

    let source_bytes: &[u8] = b"gdrive real cloud round trip test payload";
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
        &staging_pending,
        None,
    )
    .await
    .expect("upload_file must succeed")
    .node;

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &SyncConfig::default(),
        None,
    )
    .await
    .expect("push_vault to Google Drive must succeed");

    let chunks = store
        .get_chunks(node_id)
        .await
        .expect("chunks must be queryable after upload");

    let dl_staging = temp_dir();
    let dl_pending = dl_staging.path().join("pending");
    tokio::fs::create_dir_all(&dl_pending)
        .await
        .expect("download pending dir must be created");
    for chunk in &chunks {
        let local = dl_pending.join(format!("{}.blob", chunk.blob_name));
        transport
            .download_blob(&format!("vault/{}.blob", chunk.blob_name), &local)
            .await
            .expect("download_blob from Drive must succeed");
    }

    let wrapped_bytes = node
        .file_key_wrapped
        .expect("uploaded node must carry a wrapped file key");
    let file_key = unwrap_file_key(
        &WrappedFileKey::new(wrapped_bytes),
        &FileId::from_uuid(node_id),
        &kek,
    )
    .expect("file key must unwrap with the same KEK used at upload");

    let dest_temp = temp_dir();
    let dest_path = dest_temp.path().join("output.bin");
    decrypt_file(
        &dest_path,
        node_id,
        &file_key,
        source_bytes.len() as u64,
        &chunks,
        dl_staging.path(),
        &store,
        None,
    )
    .await
    .expect("decrypt_file must succeed");

    let result = tokio::fs::read(&dest_path)
        .await
        .expect("decrypted output must be readable");

    cleanup_transport(&transport).await;

    assert_eq!(
        result, source_bytes,
        "decrypted bytes must be identical to the original after Drive round trip"
    );
}

// ---------------------------------------------------------------------------
// P6/Drive: what is left of deleted files
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_gdrive_deleted_list_is_gone_and_deleted_blob_is_in_the_trash() {
    let creds = gdrive_test_config();
    let path_prefix = format!("arx-runa-test/ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_gdrive_transport(&config_path, &path_prefix, &creds);

    delete_a_list_and_a_blob(&transport).await;

    let visible = transport.list_blobs("").await.unwrap();
    let folder = format!("arxdrivetest:{path_prefix}");
    let in_trash = ask_rclone(
        &config_path,
        &["lsf", "-R", "--files-only", "--drive-trashed-only", &folder],
    );

    assert!(visible.is_empty(), "{visible:?}");
    assert_eq!(in_trash, [DELETED_BLOB]);
}

/// A shared file must be fetched completely, but never more than the package says.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_gdrive_download_stops_at_the_limit() {
    let path_prefix = format!("arx-runa-test/ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_gdrive_transport(&config_path, &path_prefix, &gdrive_test_config());

    download_with_a_limit(&transport).await;
}

// ---------------------------------------------------------------------------
// P6/OneDrive: push_vault → manifest blob present in OneDrive
// ---------------------------------------------------------------------------

/// Pushes an empty vault to a real OneDrive folder and verifies the manifest
/// backup blob is present, confirming rclone ↔ OneDrive OAuth works.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_onedrive_push_vault_manifest_blob_present_after_sync() {
    let creds = onedrive_test_config();
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);

    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let staging = temp_dir();

    let path_prefix = format!("arx-runa-test/ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_onedrive_transport(
        &config_path,
        &path_prefix,
        &creds.refresh_token,
        &creds.drive_id,
    );

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &SyncConfig::default(),
        None,
    )
    .await
    .expect("push_vault to OneDrive must succeed");

    let blobs = transport
        .list_blobs("")
        .await
        .expect("list_blobs must succeed after OneDrive push");

    cleanup_transport(&transport).await;

    assert!(
        blobs.contains(&MANIFEST_BACKUP_BLOB_NAME.to_owned()),
        "manifest backup blob must be present in OneDrive after push; listed blobs: {blobs:?}"
    );
}

// ---------------------------------------------------------------------------
// P6/OneDrive: full round trip — bytes survive upload to OneDrive and back
// ---------------------------------------------------------------------------

/// Uploads a file, pushes to real OneDrive, downloads the encrypted chunk
/// back, and decrypts — asserting the recovered bytes are identical.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_onedrive_backup_round_trip_bytes_survive_upload_and_download() {
    let creds = onedrive_test_config();
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
    let kek = KeyEncryptionKey::from_bytes(derived.key_encryption_key);

    let store = SqlCipherMetadataStore::open(&vault.vault_db_path, &derived.sqlcipher_key)
        .await
        .expect("store must open");
    let staging = temp_dir();
    let staging_pending = staging.path().join("pending");
    tokio::fs::create_dir_all(&staging_pending)
        .await
        .expect("staging/pending must be created");

    let path_prefix = format!("arx-runa-test/ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_onedrive_transport(
        &config_path,
        &path_prefix,
        &creds.refresh_token,
        &creds.drive_id,
    );

    let source_bytes: &[u8] = b"onedrive real cloud round trip test payload";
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
        &staging_pending,
        None,
    )
    .await
    .expect("upload_file must succeed")
    .node;

    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store,
        &transport,
        &vault.header,
        staging.path(),
        &SyncConfig::default(),
        None,
    )
    .await
    .expect("push_vault to OneDrive must succeed");

    let chunks = store
        .get_chunks(node_id)
        .await
        .expect("chunks must be queryable after upload");

    let dl_staging = temp_dir();
    let dl_pending = dl_staging.path().join("pending");
    tokio::fs::create_dir_all(&dl_pending)
        .await
        .expect("download pending dir must be created");
    for chunk in &chunks {
        let local = dl_pending.join(format!("{}.blob", chunk.blob_name));
        transport
            .download_blob(&format!("vault/{}.blob", chunk.blob_name), &local)
            .await
            .expect("download_blob from OneDrive must succeed");
    }

    let wrapped_bytes = node
        .file_key_wrapped
        .expect("uploaded node must carry a wrapped file key");
    let file_key = unwrap_file_key(
        &WrappedFileKey::new(wrapped_bytes),
        &FileId::from_uuid(node_id),
        &kek,
    )
    .expect("file key must unwrap with the same KEK used at upload");

    let dest_temp = temp_dir();
    let dest_path = dest_temp.path().join("output.bin");
    decrypt_file(
        &dest_path,
        node_id,
        &file_key,
        source_bytes.len() as u64,
        &chunks,
        dl_staging.path(),
        &store,
        None,
    )
    .await
    .expect("decrypt_file must succeed");

    let result = tokio::fs::read(&dest_path)
        .await
        .expect("decrypted output must be readable");

    cleanup_transport(&transport).await;

    assert_eq!(
        result, source_bytes,
        "decrypted bytes must be identical to the original after OneDrive round trip"
    );
}

// ---------------------------------------------------------------------------
// P6/OneDrive: what is left of deleted files
// ---------------------------------------------------------------------------

/// Asks OneDrive to bring a deleted file back, and returns whether it could. It can as long as the file
/// is in the trash. Nothing in rclone shows that.
async fn onedrive_can_restore(config_path: &Path, drive_id: &str, item_id: &str) -> bool {
    let config = std::fs::read_to_string(config_path).unwrap();
    let token = config
        .lines()
        .find_map(|line| line.strip_prefix("token = "))
        .expect("rclone must have saved its new token");
    let token: serde_json::Value = serde_json::from_str(token).unwrap();
    let response = reqwest::Client::new()
        .post(format!(
            "https://graph.microsoft.com/v1.0/drives/{drive_id}/items/{item_id}/restore"
        ))
        .bearer_auth(token["access_token"].as_str().unwrap())
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("OneDrive must answer");
    let status = response.status();
    assert!(
        status.is_success() || status == reqwest::StatusCode::NOT_FOUND,
        "OneDrive must say whether it has the file: {status}"
    );
    status.is_success()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a login, see docs/guides/development.md"]
async fn test_onedrive_deleted_list_is_gone_and_deleted_blob_is_in_the_trash() {
    let creds = onedrive_test_config();
    let path_prefix = format!("arx-runa-test/ci-{}", Uuid::new_v4().simple());
    let config_temp = temp_dir();
    let config_path = config_temp.path().join("rclone.conf");
    let transport = build_onedrive_transport(
        &config_path,
        &path_prefix,
        &creds.refresh_token,
        &creds.drive_id,
    );
    for path in [DELETED_LIST, DELETED_BLOB] {
        upload_text(&transport, path, path).await;
    }
    let [list_id, blob_id] = [DELETED_LIST, DELETED_BLOB].map(|path| {
        let file = format!("arxonedrivetest:{path_prefix}/{path}");
        let answer = ask_rclone(&config_path, &["lsjson", "--stat", &file]).concat();
        // rclone lists the braces and the lines in between, so only the ID is taken.
        let (_, id) = answer.split_once("\"ID\":").expect("the file has an ID");
        let id = id.split('"').nth(1).unwrap();
        id.rsplit('#').next().unwrap().to_owned()
    });

    transport.delete_for_good(DELETED_LIST).await.unwrap();
    transport.move_to_trash(DELETED_BLOB).await.unwrap();

    let visible = transport.list_blobs("").await.unwrap();
    let has_list = onedrive_can_restore(&config_path, &creds.drive_id, &list_id).await;
    let has_blob = onedrive_can_restore(&config_path, &creds.drive_id, &blob_id).await;
    cleanup_transport(&transport).await;

    assert!(visible.is_empty(), "{visible:?}");
    assert!(!has_list, "the list must be gone for good");
    assert!(has_blob, "the blob must be in the trash");
}
