//! Scenario tests: the login of a storage is only in memory, and gone after a lock (Decision-015).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use uuid::Uuid;

use crate::auth::ceremonies::test_support::*;
use crate::auth::{SessionEvent, SessionManager};
use crate::platform::application_directories::data_directory;
use crate::storage::cloud::connection::Connector;
use crate::storage::cloud::destination_session::{DestinationSession, insert_destination_session};
use crate::storage::cloud::login::Login;
use crate::storage::cloud::pause::Pause;
use crate::storage::cloud::{CloudTransport, CloudTransportError};
use crate::storage::{DestinationType, RcloneTransport};
use crate::tests::bundled_rclone::bundled_rclone;
use crate::tests::imitated_onedrive::ImitatedOneDrive;
use crate::ui::AppState;
use crate::ui::auth_commands::try_build_and_swap_rclone_transport;
use crate::ui::commands_common::prepare_opened_vault;
use crate::ui::vault_paths::vault_staging_dir;

/// Returns the files of the app that have `secret` in them: in its own folders, and in those that it makes in
/// the system's temporary folder.
fn files_with(secret: &str) -> Vec<PathBuf> {
    let in_temporary_folder = std::fs::read_dir(std::env::temp_dir()).unwrap();
    let folders = in_temporary_folder
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("arx-runa-"))
        .map(|entry| entry.path())
        .chain(data_directory());
    folders
        .flat_map(walkdir::WalkDir::new)
        .flatten()
        .map(walkdir::DirEntry::into_path)
        .filter(|path| has_text(path, secret))
        .collect()
}

fn has_text(path: &Path, text: &str) -> bool {
    // Folders, and files of other tests that are gone by now, can't be read.
    std::fs::read(path).is_ok_and(|contents| {
        contents
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    })
}

/// A cloud that is a folder on this computer. rclone knows it with a login, and `secret` is a part of that.
fn cloud_in(folder: &Path, secret: &str) -> DestinationSession {
    let settings = [
        ("remote", folder.to_str().unwrap()),
        ("description", secret),
    ];
    DestinationSession {
        destination_id: Uuid::new_v4().to_string(),
        label: "Cloud".to_owned(),
        destination_type: DestinationType::Cloud,
        login: Login::new("alias", settings),
        bucket: String::new(),
        path_prefix: "vault".to_owned(),
        is_primary: true,
        device_id: None,
    }
}

/// OneDrive can ask for minutes, and the window looked as if the sync hung.
#[tokio::test(flavor = "multi_thread")]
async fn test_pause_that_a_cloud_asks_for_is_told_with_the_name_of_the_storage() {
    let vault = create_tier_one_vault().await;
    let mut events = vault.session.subscribe();
    let cloud = ImitatedOneDrive::start();
    let mut destination = cloud_in(Path::new(""), "");
    destination.login = cloud.login();
    let connector = connector_of(&vault.session).await;
    let storage = connector.connect(&destination).unwrap();

    cloud.ask_for_pause(Duration::from_secs(6));
    storage.move_to_trash("vault/a.blob").await.unwrap();

    let mut pauses = Vec::new();
    while pauses.last() != Some(&None) {
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
        if let SessionEvent::CloudPause(event) = event.unwrap().unwrap() {
            assert_eq!(event.storage, "Cloud");
            pauses.push(event.pause);
        }
    }
    assert!(matches!(pauses[0], Some(Pause::Asked { .. })), "{pauses:?}");
    assert_eq!(cloud.deleted(), ["a.blob"]);
    vault.session.lock().await;
}

async fn connector_of(session: &SessionManager) -> Connector {
    Connector {
        rclone_binary_path: bundled_rclone(),
        connections: session.connections().await.unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_login_of_an_open_vault_is_not_on_the_disk() {
    let mut vault = create_tier_one_vault().await;
    let store = vault.session.get_metadata_store().await.unwrap();
    let secret = format!("secret-{}", Uuid::new_v4());
    let destination = cloud_in(temp_dir().path(), &secret);
    insert_destination_session(&store, &destination)
        .await
        .unwrap();
    let mut state = AppState::construct_default();
    let session = std::mem::replace(&mut vault.session, test_session_manager());
    state.session_manager = Arc::new(session);

    try_build_and_swap_rclone_transport(&state, &store).await;

    let connected = state.cloud_transport.read().await.clone();
    let found = files_with(&secret);
    state.session_manager.lock().await;
    assert_eq!(
        connected.destination_id(),
        Some(&*destination.destination_id)
    );
    assert!(found.is_empty(), "the login is in {found:?}");
}

/// Version 0.1.10 and older wrote logins into the vault's own folder, and left them there after a crash.
#[tokio::test(flavor = "multi_thread")]
async fn test_opening_a_vault_removes_logins_that_an_older_version_has_left() {
    let vault = create_vault_on_disk(crate::auth::Tier::One).await;
    let vault_id = vault.vault_id.to_uuid().to_string();
    let staging_dir = vault_staging_dir(&vault_id);
    std::fs::create_dir_all(staging_dir.join("pending")).unwrap();
    let logins = [
        ".rclone-backup-1.conf",
        ".rclone-login-check.conf",
        "rcpt-2.conf",
    ];
    for name in logins {
        std::fs::write(staging_dir.join(name), "key = secret").unwrap();
    }
    let other_file = staging_dir.join("other.txt");
    std::fs::write(&other_file, "").unwrap();

    let store = vault.open_store().await;
    prepare_opened_vault(&AppState::construct_default(), &store, &vault_id).await;

    assert!(logins.iter().all(|name| !staging_dir.join(name).exists()));
    assert!(other_file.exists());
}

/// Syncs a vault with the real rclone, and looks for the login all the time.
#[tokio::test(flavor = "multi_thread")]
async fn test_login_is_never_on_the_disk_during_a_sync() {
    let vault = create_vault_on_disk(crate::auth::Tier::One).await;
    let cloud_folder = temp_dir();
    let secret = format!("secret-{}", Uuid::new_v4());
    let destination = cloud_in(cloud_folder.path(), &secret);
    let connector = connector_of(&vault.session).await;
    let cloud = connector.connect(&destination).unwrap();
    let is_done = Arc::new(AtomicBool::new(false));
    let search = tokio::task::spawn_blocking({
        let (secret, is_done) = (secret.clone(), Arc::clone(&is_done));
        // The folder of this test is only known on its own threads, so it is looked up here.
        move || {
            let mut found = Vec::new();
            while !is_done.load(Ordering::Relaxed) {
                found.extend(files_with(&secret));
                std::thread::sleep(Duration::from_millis(20));
            }
            found
        }
    });

    let synced = vault.sync_with(&*cloud).await;
    is_done.store(true, Ordering::Relaxed);

    synced.expect("the sync must work");
    let found = search.await.unwrap();
    assert!(found.is_empty(), "the login was in {found:?}");
    let header = cloud_folder.path().join("vault/vault-header.json");
    assert!(header.exists(), "the vault must be in the cloud");
}

/// A command that still runs must neither go on nor start rclone again. `RcloneTransport::close` only returns when
/// rclone has ended, see the tests in `platform/program_of_the_app.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_closes_every_connection_of_the_vault() {
    let vault = create_tier_one_vault().await;
    let folders = [temp_dir(), temp_dir()];
    let connector = connector_of(&vault.session).await;
    let clouds: Vec<Arc<RcloneTransport>> = folders
        .iter()
        .map(|folder| connector.connect(&cloud_in(folder.path(), "s")).unwrap())
        .collect();
    let file = folders[0].path().join("file");
    std::fs::write(&file, "content").unwrap();
    for cloud in &clouds {
        cloud.upload_blob(&file, "vault/a.blob").await.unwrap();
    }

    tokio::time::timeout(Duration::from_secs(60), vault.session.lock())
        .await
        .expect("the lock must not hang");

    for cloud in &clouds {
        let result = cloud.list_blobs("").await;
        assert!(
            matches!(result, Err(CloudTransportError::ConnectionClosed)),
            "{result:?}"
        );
    }
    let new_one = connector.connect(&cloud_in(folders[0].path(), "s"));
    assert!(matches!(
        new_one,
        Err(CloudTransportError::ConnectionClosed)
    ));
}
