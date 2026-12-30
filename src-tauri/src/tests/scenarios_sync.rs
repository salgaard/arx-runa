//! Scenario tests: cross-device sync (Use Case 2 — Cross-Device Access).
//!
//! Tests snapshot_counter conflict detection and conflict-copy renaming.

use super::vault_of;
use std::sync::Arc;

use tauri::Manager as _;
use tauri::ipc::Channel;

use super::scenarios_destinations::destination;
use crate::auth::ceremonies::test_support::*;
use crate::crypto::{ManifestKey, SqlcipherKey};
use crate::storage::cloud::destination_session::insert_destination_session;
use crate::storage::cloud::missing_files::conflict_name;
use crate::storage::{SqlCipherMetadataStore, SyncConfig, SyncError, push_vault};
use crate::ui::destination_commands::set_primary_destination;
use crate::ui::error::IpcError;
use crate::ui::state::AppState;
use crate::ui::sync_commands::pull_and_reconcile;

/// Conflict copy name appends the expected suffix before the file extension.
#[test]
fn test_conflict_copy_name_has_correct_suffix_before_extension() {
    let result = conflict_name("photo.jpg");
    assert!(
        result.ends_with(".jpg"),
        "extension must be preserved, got: {result}"
    );
    assert!(
        result.contains("conflicted copy"),
        "name must contain 'conflicted copy', got: {result}"
    );
    assert!(
        result.starts_with("photo"),
        "original stem must be preserved, got: {result}"
    );
}

/// Conflict copy for a file without an extension appends the suffix at the end.
#[test]
fn test_conflict_copy_name_no_extension_suffix_appended_at_end() {
    let result = conflict_name("Makefile");
    assert!(
        result.starts_with("Makefile"),
        "original name must be preserved as prefix, got: {result}"
    );
    assert!(
        result.contains("conflicted copy"),
        "name must contain 'conflicted copy', got: {result}"
    );
}

// ---------------------------------------------------------------------------
// UC2: snapshot_counter conflict detection
// ---------------------------------------------------------------------------

/// Device A pushes (counter → 1), device B is initialised from A's DB and pushes (counter → 2),
/// then A's second push detects the stale counter and returns SyncError::Conflict.
#[tokio::test(flavor = "multi_thread")]
async fn test_push_detects_stale_manifest_snapshot_counter_returns_conflict() {
    let vault = create_tier_one_vault().await;
    let derived = derive_vault_keys_tier_one(&vault);
    let sqlcipher_key = SqlcipherKey::from_bytes(derived.sqlcipher_key);
    let manifest_key = ManifestKey::from_bytes(derived.manifest_key);
    let sync_config = SyncConfig::default();

    let store_a =
        SqlCipherMetadataStore::open_with_bytes(&vault.vault_db_path, &derived.sqlcipher_key)
            .await
            .expect("device A store must open");
    let staging_a = temp_dir();

    // Device A: first push → cloud counter = 1, A's DB counter = 1.
    push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store_a,
        &vault.cloud,
        &vault.header,
        staging_a.path(),
        &sync_config,
        None,
    )
    .await
    .expect("device A first push must succeed");

    // Device B: copy A's DB (counter = 1) to a new path and push → cloud counter = 2.
    let device_b_temp = temp_dir();
    let device_b_db = device_b_temp.path().join("vault-b.db");
    tokio::fs::copy(&vault.vault_db_path, &device_b_db)
        .await
        .expect("vault DB copy to device B must succeed");
    let store_b = SqlCipherMetadataStore::open_with_bytes(&device_b_db, &derived.sqlcipher_key)
        .await
        .expect("device B store must open");
    let staging_b = temp_dir();

    push_vault(
        &device_b_db,
        &sqlcipher_key,
        &manifest_key,
        &store_b,
        &vault.cloud,
        &vault.header,
        staging_b.path(),
        &sync_config,
        None,
    )
    .await
    .expect("device B push must succeed");

    // Device A: second push → local counter = 1, cloud counter = 2 → Conflict.
    let result = push_vault(
        &vault.vault_db_path,
        &sqlcipher_key,
        &manifest_key,
        &store_a,
        &vault.cloud,
        &vault.header,
        staging_a.path(),
        &sync_config,
        None,
    )
    .await;

    assert!(
        matches!(result, Err(SyncError::Conflict(_))),
        "second push from device A must return SyncError::Conflict, got: {result:?}"
    );
}

/// "Pull latest" replaces the whole database, so what a sync or a change of primary storage
/// writes at the same time would be lost without a word.
#[tokio::test(flavor = "multi_thread")]
async fn test_pull_and_change_of_primary_wait_for_a_running_sync() {
    let vault = create_tier_one_vault().await;
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(vault.session);
    let app = tauri::test::mock_app();
    app.manage(state);
    let state = app.state::<AppState>();

    let running_sync = state
        .session_manager
        .vault()
        .unwrap()
        .lock_out_sync()
        .unwrap();
    let pull = pull_and_reconcile(Channel::new(|_| Ok(())), vault_of(&app), app.state()).await;
    let change = set_primary_destination("backup".to_owned(), true, vault_of(&app)).await;
    drop(running_sync);

    let expected = "A sync is running. Try again when it is done.";
    assert!(
        matches!(&pull, Err(IpcError::InvalidInput(message)) if message == expected),
        "{pull:?}"
    );
    assert!(
        matches!(&change, Err(IpcError::InvalidInput(message)) if message == expected),
        "{change:?}"
    );
    // Tauri never drops the state of a test app, so the database would stay open.
    state.session_manager.lock().await;
}

/// The vault can already have its new storage when the connection to it fails. The next sync must not go to
/// the old one: the vault has forgotten which copy it saw last there.
#[tokio::test(flavor = "multi_thread")]
async fn test_failed_connection_to_a_new_storage_ends_the_one_to_the_old_storage() {
    let vault = create_tier_one_vault().await;
    let store = vault.session.get_metadata_store().await.unwrap();
    let mut backup = destination("backup", false);
    // rclone can't have a folder that starts like this, so the connection fails.
    backup.path_prefix = "/vault".to_owned();
    for destination in [destination("storage", true), backup] {
        insert_destination_session(&store, &destination)
            .await
            .expect("the destination must be saved");
    }
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(vault.session);
    state
        .session_manager
        .use_storage(Arc::new(vault.cloud.clone()));
    let app = tauri::test::mock_app();
    app.manage(state);

    let result = set_primary_destination("backup".to_owned(), true, vault_of(&app)).await;

    assert!(result.is_err(), "{result:?}");
    let state = app.state::<AppState>();
    let connected = state.session_manager.storage();
    assert!(!connected.is_configured(), "still the old storage");
    drop(store);
    // Tauri never drops the state of a test app, so the database would stay open.
    state.session_manager.lock().await;
}
