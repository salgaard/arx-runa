//! Scenario tests: the storage that a user chooses for a new vault, a backup or a vault to fetch.

use std::path::Path;
use std::sync::Arc;

use tauri::ipc::Channel;
use tauri::{Manager as _, State};

use crate::auth::Tier;
use crate::auth::ceremonies::test_support::{
    LocalOnlyCloudTransport, create_tier_one_vault, create_vault_on_disk, temp_dir,
    test_session_manager,
};
use crate::storage::BackupSyncMode;
use crate::storage::cloud::chosen_storage::{
    ChosenStorage, ChosenStorageError, StorageUse, TemporaryConnection, prepare_for_new_vault,
};
use crate::storage::cloud::destination_session::{
    DestinationType, insert_destination_session, list_destination_sessions, set_primary_destination,
};
use crate::storage::cloud::mock::MockCloudTransport;
use crate::storage::cloud::storage_folder::StorageFolderError;
use crate::storage::cloud::{CloudTransport, CloudTransportError, VAULT_HEADER_BLOB_NAME};
use crate::storage::device_id::get_or_create_device_id;
use crate::tests::bundled_rclone::bundled_rclone;
use crate::ui::auth_commands::{create_vault, setup_recovery, try_build_and_swap_rclone_transport};
use crate::ui::destination_commands::add_destination;
use crate::ui::error::IpcError;
use crate::ui::state::AppState;
use crate::ui::sync_commands::{get_backup_health, pull_and_reconcile, sync_backup, sync_to_cloud};
use crate::ui::types::AuthResponse;
use crate::ui::vault_paths::list_local_vaults;

const PASSWORD: &str = "correct horse battery staple";

fn folder(path: impl AsRef<Path>) -> ChosenStorage {
    ChosenStorage::Folder {
        path: path.as_ref().to_string_lossy().into_owned(),
    }
}

fn cloud(login: &str, bucket: &str, folder: &str) -> ChosenStorage {
    ChosenStorage::Cloud {
        login: login.to_owned(),
        bucket: bucket.to_owned(),
        folder: folder.to_owned(),
    }
}

fn backup() -> StorageUse {
    StorageUse::NewBackup {
        name: "Backup".to_owned(),
        mode: BackupSyncMode::Mirror,
    }
}

async fn create_vault_in(
    storage: ChosenStorage,
    state: State<'_, AppState>,
) -> Result<AuthResponse, IpcError> {
    create_vault(
        "My vault".to_owned(),
        PASSWORD.to_owned(),
        1,
        None,
        storage,
        4_194_304,
        false,
        Channel::new(|_| Ok(())),
        state,
    )
    .await
}

/// Known issue 39: a vault without a folder opened, but nothing could be saved outside it.
#[tokio::test(flavor = "multi_thread")]
async fn test_vault_without_a_usable_storage_is_refused_and_leaves_nothing_behind() {
    let full_folder = temp_dir();
    std::fs::write(full_folder.path().join(VAULT_HEADER_BLOB_NAME), "{}").unwrap();
    let file = full_folder.path().join("file");
    std::fs::write(&file, "").unwrap();

    for storage in [
        folder(""),
        folder("backup"),
        folder("../backup"),
        folder(dirs::home_dir().unwrap()),
        // Can't be created, because a file is in the way.
        folder(file.join("vault")),
        folder(full_folder.path()),
        cloud("", "", "arx-runa"),
        cloud("[b2]\ntype = b2\naccount = a\nkey = k\n", "", "arx-runa"),
    ] {
        let app = tauri::test::mock_app();
        app.manage(AppState::construct_default());
        let what = format!("{storage:?}");
        let result = create_vault_in(storage, app.state()).await;
        app.state::<AppState>().session_manager.lock().await;
        assert!(
            matches!(
                result,
                Err(IpcError::InvalidInput(_) | IpcError::AlreadyExists(_))
            ),
            "{what}: {:?}",
            result.err()
        );
    }
    assert!(list_local_vaults().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn test_new_vault_saves_its_folder_for_this_device() {
    let storage = temp_dir();
    let chosen = storage.path().join("not there yet");
    let app = tauri::test::mock_app();
    app.manage(AppState::construct_default());

    create_vault_in(folder(&chosen), app.state())
        .await
        .expect("a folder that can be created is fine");

    let state = app.state::<AppState>();
    let store = state.session_manager.get_metadata_store().await.unwrap();
    let destinations = list_destination_sessions(&store).await.unwrap();
    state.session_manager.lock().await;
    let [destination] = &destinations[..] else {
        panic!("one destination, not {}", destinations.len());
    };
    assert!(destination.is_primary);
    assert_eq!(destination.label, "Folder or drive");
    assert_eq!(destination.destination_type, DestinationType::LocalPath);
    assert_eq!(Path::new(&destination.path_prefix), chosen);
    assert!(chosen.is_dir());
}

/// The three uses share one check. Only a vault that is already there can be anywhere.
#[tokio::test]
async fn test_shared_places_are_refused_for_new_files_only() {
    let home = dirs::home_dir().unwrap();
    for storage_use in [StorageUse::NewVault, backup()] {
        assert!(matches!(
            folder(&home).into_destination(storage_use).await,
            Err(ChosenStorageError::Folder(StorageFolderError::HomeFolder))
        ));
    }
    folder(&home)
        .into_destination(StorageUse::ExistingVault)
        .await
        .expect("a vault that is there must stay reachable");

    for storage_use in [StorageUse::NewVault, StorageUse::ExistingVault, backup()] {
        assert!(matches!(
            folder("backup").into_destination(storage_use).await,
            Err(ChosenStorageError::Folder(StorageFolderError::NotAFullPath))
        ));
    }
}

#[tokio::test]
async fn test_cloud_storage_is_only_accepted_when_it_is_complete() {
    use ChosenStorageError as E;
    const B2: &str = "[backblaze_b2]\ntype = b2\naccount = a\nkey = k\n";
    const S3: &str = "[s3]\ntype = s3\nprovider = Wasabi\n";
    const DRIVE: &str = "[drive]\ntype = drive\ntoken = t\n";

    let refused = |storage: ChosenStorage| async {
        storage
            .into_destination(StorageUse::NewVault)
            .await
            .expect_err("must be refused")
    };
    assert!(matches!(
        refused(cloud(" \n", "", "")).await,
        E::LoginMissing
    ));
    for login in [
        "type = drive\n",
        "[a]\ntoken = t\n",
        "[a]\ntype = drive\n[b]\ntype = b2\n",
    ] {
        assert!(matches!(
            refused(cloud(login, "", "")).await,
            E::LoginInvalid
        ));
    }
    // Not a cloud, and rclone would look for the folder where the app was started.
    let local = refused(cloud("[usb]\ntype = local\n", "", "backup")).await;
    assert!(matches!(local, E::LoginIsForAFolder));
    const SMB: &str = "[nas]\ntype = smb\nhost = nas\n";
    for login in [B2, S3, SMB] {
        assert!(matches!(
            refused(cloud(login, "", "vault")).await,
            E::BucketMissing
        ));
    }
    for (bucket, folder) in [
        ("", "/vault"),
        ("", "my vault"),
        ("a:b", "vault"),
        ("", "../a"),
    ] {
        assert!(matches!(
            refused(cloud(DRIVE, bucket, folder)).await,
            E::CloudFolderInvalid
        ));
    }
    let nameless = StorageUse::NewBackup {
        name: " ".to_owned(),
        mode: BackupSyncMode::Mirror,
    };
    assert!(matches!(
        cloud(DRIVE, "", "").into_destination(nameless).await,
        Err(E::NameMissing)
    ));

    let destination = cloud(B2, "bucket", "a/b")
        .into_destination(StorageUse::NewVault)
        .await
        .unwrap();
    assert!(destination.is_primary);
    assert_eq!(destination.backup_mode, None);
    assert_eq!(destination.label, "Backblaze B2");
    assert_eq!(destination.device_id, None);
    assert_eq!(
        (&*destination.bucket, &*destination.path_prefix),
        ("bucket", "a/b")
    );

    let destination = cloud(DRIVE, "", "")
        .into_destination(backup())
        .await
        .unwrap();
    assert!(!destination.is_primary);
    assert_eq!(destination.backup_mode, Some(BackupSyncMode::Mirror));
    assert_eq!(destination.label, "Backup");
    assert_eq!(destination.storage_name(), "Google Drive");
}

#[test]
fn test_message_about_a_bucket_names_the_storage_that_was_chosen() {
    for error in [
        ChosenStorageError::BucketNameTaken {
            storage_name: "Rclone (s3)".to_owned(),
            bucket: "bucket".to_owned(),
        },
        ChosenStorageError::BucketNotCreated {
            storage_name: "Rclone (s3)".to_owned(),
            source: CloudTransportError::AuthenticationFailed,
        },
    ] {
        let message = error.to_string();
        assert!(message.contains("Rclone (s3)"), "{message}");
        assert!(!message.contains("Backblaze"), "{message}");
    }
}

#[tokio::test]
async fn test_new_vault_is_refused_where_a_vault_already_is() {
    let directory = temp_dir();
    let header = directory.path().join("header.json");
    std::fs::write(&header, "{}").unwrap();
    let in_cloud = MockCloudTransport::new();
    let destination = cloud("[drive]\ntype = drive\n", "", "arx-runa")
        .into_destination(StorageUse::NewVault)
        .await
        .unwrap();
    prepare_for_new_vault(&destination, &in_cloud)
        .await
        .expect("an empty folder in the cloud is fine");
    // Only the header: a vault that was never synced. It can't be recovered, so don't advise that.
    in_cloud
        .upload_blob(&header, VAULT_HEADER_BLOB_NAME)
        .await
        .unwrap();
    let result = prepare_for_new_vault(&destination, &in_cloud).await;
    assert!(matches!(
        result,
        Err(ChosenStorageError::HasAVaultWithoutFiles)
    ));
    for file in ["manifest/manifest-backup.blob", "vault/a.blob"] {
        in_cloud.upload_blob(&header, file).await.unwrap();
        let result = prepare_for_new_vault(&destination, &in_cloud).await;
        assert!(
            matches!(result, Err(ChosenStorageError::HasAVault)),
            "{file}"
        );
        in_cloud.delete_for_good(file).await.unwrap();
    }

    let chosen = directory.path().join("storage");
    let destination = folder(&chosen)
        .into_destination(StorageUse::NewVault)
        .await
        .unwrap();
    prepare_for_new_vault(&destination, &in_cloud)
        .await
        .expect("an empty folder is fine");
    assert_eq!(
        std::fs::read_dir(&chosen).unwrap().count(),
        0,
        "the file that tests the folder must be gone"
    );
    std::fs::write(chosen.join(VAULT_HEADER_BLOB_NAME), "{}").unwrap();
    let result = prepare_for_new_vault(&destination, &in_cloud).await;
    assert!(matches!(
        result,
        Err(ChosenStorageError::HasAVaultWithoutFiles)
    ));
    std::fs::create_dir(chosen.join("vault")).unwrap();
    let result = prepare_for_new_vault(&destination, &in_cloud).await;
    assert!(matches!(result, Err(ChosenStorageError::HasAVault)));
}

/// Saves a file in the folder with the real rclone, and reads it back without rclone.
async fn assert_rclone_can_use(chosen: &Path, on_disk: &Path) {
    let destination = folder(chosen)
        .into_destination(StorageUse::NewVault)
        .await
        .unwrap();
    let connection = TemporaryConnection::open(&destination, bundled_rclone())
        .await
        .unwrap();
    prepare_for_new_vault(&destination, connection.transport())
        .await
        .unwrap();
    let directory = temp_dir();
    let file = directory.path().join("file");
    std::fs::write(&file, "content").unwrap();

    connection
        .transport()
        .upload_blob(&file, "vault/a.blob")
        .await
        .unwrap();

    let saved = std::fs::read_to_string(on_disk.join("vault").join("a.blob"));
    assert_eq!(saved.unwrap(), "content", "{}", chosen.display());
}

#[tokio::test]
async fn test_rclone_saves_in_exactly_the_folder_that_was_chosen() {
    let directory = temp_dir();
    // rclone puts other characters in the place of some full-width ones, unless it is told not to.
    for name in [
        "storage",
        "my vault, version 1..2 (æ)",
        "写真：2024？",
        "a‛b．",
    ] {
        let chosen = directory.path().join(name);
        assert_rclone_can_use(&chosen, &chosen).await;
    }
}

/// The form offers a network share, but a second check of the path refused every `\\server`.
/// Windows shares each drive with the administrators of the computer, so this needs no server.
#[cfg(windows)]
#[tokio::test]
async fn test_rclone_can_use_a_network_share() {
    let directory = temp_dir();
    let path = directory.path().to_string_lossy().into_owned();
    let share = format!(r"\\localhost\{}", path.replacen(':', "$", 1));
    if std::fs::read_dir(&share).is_err() {
        eprintln!("skipped: this computer doesn't share its drives");
        return;
    }
    assert_rclone_can_use(
        &Path::new(&share).join("vault"),
        &directory.path().join("vault"),
    )
    .await;
}

/// `sync_backup` only uses the folders of this device. The first storage of a vault didn't say which
/// device it belongs to, so no device copied anything to it any more.
#[tokio::test(flavor = "multi_thread")]
async fn test_first_folder_stays_a_backup_when_another_storage_becomes_the_primary() {
    let vault = create_tier_one_vault().await;
    let store = vault.session.get_metadata_store().await.unwrap();
    let directory = temp_dir();
    let first = folder(directory.path().join("first"))
        .into_destination(StorageUse::NewVault)
        .await
        .unwrap();
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(vault.session);
    let app = tauri::test::mock_app();
    app.manage(state);
    insert_destination_session(&store, &first).await.unwrap();

    let second = add_destination(
        "Second".to_owned(),
        BackupSyncMode::Accumulating,
        folder(directory.path().join("second")),
        app.state(),
    )
    .await
    .unwrap();
    assert_eq!(second.storage_name, "Folder or drive");
    set_primary_destination(&store, &second.destination_id)
        .await
        .unwrap();

    let this_device = get_or_create_device_id().await.unwrap();
    let destinations = list_destination_sessions(&store).await.unwrap();
    app.state::<AppState>().session_manager.lock().await;
    let first = destinations
        .iter()
        .find(|destination| destination.destination_id == first.destination_id)
        .unwrap();
    assert_eq!(first.backup_mode, Some(BackupSyncMode::Mirror));
    assert_eq!(first.device_id, Some(this_device));
}

/// A vault from an older version can still have no storage. These commands only said "Manifest backup
/// error" and "Vault configuration error".
#[tokio::test(flavor = "multi_thread")]
async fn test_vault_without_a_storage_tells_the_user_to_add_one() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(std::mem::replace(
        &mut vault.session,
        test_session_manager(),
    ));
    state
        .swap_cloud_transport(Arc::new(LocalOnlyCloudTransport))
        .await;
    let app = tauri::test::mock_app();
    app.manage(state);

    let results = [
        sync_to_cloud(Channel::new(|_| Ok(())), app.state())
            .await
            .map(|_| ()),
        pull_and_reconcile(Channel::new(|_| Ok(())), app.state())
            .await
            .map(|_| ()),
        setup_recovery(PASSWORD.to_owned(), None, app.state())
            .await
            .map(|_| ()),
    ];

    app.state::<AppState>().session_manager.lock().await;
    for result in results {
        assert!(
            matches!(&result, Err(IpcError::InvalidInput(text)) if text.contains("Destinations page")),
            "{result:?}"
        );
    }
}

/// The automatic lock keeps the connection of the vault that was open.
#[tokio::test(flavor = "multi_thread")]
async fn test_vault_without_a_storage_never_uses_the_one_of_the_last_vault() {
    let vault = create_tier_one_vault().await;
    let store = vault.session.get_metadata_store().await.unwrap();
    let state = AppState::construct_default();
    let of_last_vault = MockCloudTransport::new();
    let directory = temp_dir();
    let file = directory.path().join("file");
    std::fs::write(&file, "content").unwrap();
    of_last_vault.upload_blob(&file, "file").await.unwrap();
    state.swap_cloud_transport(Arc::new(of_last_vault)).await;

    try_build_and_swap_rclone_transport(&state, &store).await;

    let connected = state.cloud_transport.read().await.clone();
    assert!(connected.list_blobs("").await.unwrap().is_empty());
    vault.session.lock().await;
}

/// Versions up to 0.1.10 accepted folders that this one refuses, such as one without a full path. The
/// backups after such a one must still get the new files.
#[tokio::test(flavor = "multi_thread")]
async fn test_backup_that_can_not_be_connected_does_not_stop_the_next_one() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let store = vault.session.get_metadata_store().await.unwrap();
    let directory = temp_dir();
    let new_backup = |path: std::path::PathBuf| folder(path).into_destination(backup());
    let mut unusable = new_backup(directory.path().join("first")).await.unwrap();
    unusable.path_prefix = "backup".to_owned();
    let second_folder = directory.path().join("second");
    let usable = new_backup(second_folder.clone()).await.unwrap();
    for destination in [&unusable, &usable] {
        insert_destination_session(&store, destination)
            .await
            .unwrap();
    }
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(std::mem::replace(
        &mut vault.session,
        test_session_manager(),
    ));
    let app = tauri::test::mock_app();
    app.manage(state);

    let result = sync_backup(None, Channel::new(|_| Ok(())), app.state()).await;

    let failed: Vec<String> = get_backup_health(app.state())
        .await
        .unwrap()
        .into_iter()
        .map(|health| health.destination_id)
        .collect();
    drop(store);
    app.state::<AppState>().session_manager.lock().await;
    let message = result.expect_err("one backup has failed").to_string();
    assert!(message.contains("\"Backup\""), "{message}");
    assert!(
        failed.contains(&unusable.destination_id),
        "it must not be shown as in sync"
    );
    // Tests have no rclone next to them, so this one normally fails too, but only after it was tried.
    assert!(
        failed.contains(&usable.destination_id)
            || second_folder.join(VAULT_HEADER_BLOB_NAME).exists()
    );
}

/// Versions up to 0.1.10 accepted such a folder, and a vault can come from another system. The files are
/// still there, so the user must not think that the vault has no storage.
#[tokio::test(flavor = "multi_thread")]
async fn test_saved_folder_that_can_not_be_used_is_named_in_the_message() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let store = vault.session.get_metadata_store().await.unwrap();
    let directory = temp_dir();
    let mut primary = folder(directory.path().join("storage"))
        .into_destination(StorageUse::NewVault)
        .await
        .unwrap();
    primary.path_prefix = "old-backup".to_owned();
    insert_destination_session(&store, &primary).await.unwrap();
    drop(store);
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(std::mem::replace(
        &mut vault.session,
        test_session_manager(),
    ));
    state
        .swap_cloud_transport(Arc::new(LocalOnlyCloudTransport))
        .await;
    let app = tauri::test::mock_app();
    app.manage(state);

    let result = sync_to_cloud(Channel::new(|_| Ok(())), app.state()).await;

    app.state::<AppState>().session_manager.lock().await;
    let message = result.expect_err("there is no connection").to_string();
    for expected in ["old-backup", "full path", "still there"] {
        assert!(message.contains(expected), "{message}");
    }
}
