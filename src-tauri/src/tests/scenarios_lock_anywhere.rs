//! Scenario tests: a lock stops each long command at every point where it waits for a cloud.
//!
//! The lock must be done at once, and nothing of the vault may be in use after it. Then the vault must open, no file
//! may be missing, and the same command must work.

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use tauri::Manager as _;
use tauri::ipc::Channel;
use tauri::test::MockRuntime;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::bundled_rclone::bundled_rclone;
use super::scenarios_destinations::StopsAnswering;
use super::scenarios_sharing::{contents_of_several_chunks, names_in};
use super::vault_of;
use crate::auth::ceremonies::test_support::*;
use crate::auth::ceremonies::unlock_vault;
use crate::auth::session::VaultHandle;
use crate::auth::{LifecycleState, SessionEvent, SessionManager, Tier};
use crate::sharing::cloud::{CreateShareRequest, prepare_share};
use crate::sharing::{Contact, ContactId, DisplayName, SharingStore};
use crate::storage::cloud::connection::Connector;
use crate::storage::cloud::destination_session::{DestinationSession, DestinationType};
use crate::storage::cloud::login::Login;
use crate::storage::vault_ops::get_or_create_root;
use crate::storage::{CloudTransport as _, MetadataStore as _, SqlCipherMetadataStore};
use crate::ui::auth_commands::change_password;
use crate::ui::error::IpcError;
use crate::ui::file_commands::{download_file, get_file_content};
use crate::ui::sharing_commands::{check_share_receipts, list_shares, revoke_share, share_file};
use crate::ui::state::AppState;
use crate::ui::sync_commands::{pull_and_reconcile, sync_to_cloud};

type App = tauri::App<MockRuntime>;
type Handle = tauri::AppHandle<MockRuntime>;
type Command = JoinHandle<Result<(), IpcError>>;

fn session_of(app: &impl tauri::Manager<MockRuntime>) -> Arc<SessionManager> {
    Arc::clone(&app.state::<AppState>().session_manager)
}

/// An app with this vault, which is open.
fn app_with(vault: &mut VaultOnDisk) -> App {
    let mut state = AppState::construct_default();
    let session = std::mem::replace(&mut vault.session, test_session_manager());
    session.use_storage(Arc::new(vault.cloud.clone()));
    state.session_manager = Arc::new(session);
    let app = tauri::test::mock_app();
    app.manage(state);
    app
}

/// Locks the vault, and checks that this is done at once and leaves nothing.
async fn lock(session: &SessionManager) {
    let store = weak_store(session).await;
    let started = Instant::now();
    session.lock().await;
    // Normally it takes milliseconds, but the computer can be busy with other tests.
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(store.upgrade().is_none(), "the database is still open");
}

/// A folder that rclone uses as if it were a cloud.
fn folder_as_cloud(folder: &std::path::Path) -> DestinationSession {
    DestinationSession {
        destination_id: "storage".to_owned(),
        label: "Folder".to_owned(),
        destination_type: DestinationType::Cloud,
        login: Login::new("alias", [("remote", folder.to_str().unwrap())]),
        bucket: String::new(),
        path_prefix: "vault".to_owned(),
        is_primary: true,
        device_id: None,
    }
}

async fn weak_store(session: &SessionManager) -> Weak<SqlCipherMetadataStore> {
    Arc::downgrade(&session.get_metadata_store().await.unwrap())
}

async fn open_again(vault: &VaultOnDisk, session: &SessionManager) {
    unlock_vault(TEST_PASSWORD, None, &vault.header_path, session)
        .await
        .expect("the vault must open again");
    session.use_storage(Arc::new(vault.cloud.clone()));
}

/// Adds a file with one part.
async fn add_file(app: &App, name: &str) -> String {
    let directory = temp_dir();
    let source = directory.path().join(name);
    std::fs::write(&source, name).unwrap();
    let added = vault_of(app)
        .add_file(&source, None, name, &|_, _| {})
        .await;
    added.unwrap().node.node_id.as_uuid().to_string()
}

/// Returns the names of all files, after opening each of them.
async fn open_all_files(app: &App) -> Vec<String> {
    let store = session_of(app).get_metadata_store().await.unwrap();
    let root = get_or_create_root(&*store).await.unwrap();
    let files = store.list_children(root).await.unwrap();
    drop(store);
    let mut names = Vec::new();
    for file in files {
        let id = file.node_id.as_uuid().to_string();
        let opened = get_file_content(id, Channel::new(|_| Ok(())), vault_of(app)).await;
        assert!(opened.is_ok(), "{} can't be opened: {opened:?}", file.name);
        names.push(file.name);
    }
    names.sort();
    names
}

/// Runs `command` again and again. Each time, the cloud answers once more before the vault is locked. `check` runs when
/// the vault is open again. Returns how many times the command was stopped before it could finish.
async fn stop_everywhere(
    vault: &VaultOnDisk,
    app: &App,
    command: impl Fn(Handle, VaultHandle) -> Command,
    check: impl AsyncFn(),
) -> usize {
    let session = session_of(app);
    for answers in 0.. {
        let cloud = Arc::new(StopsAnswering::after(answers, &vault.cloud));
        session.use_storage(cloud.clone());
        let mut running = command(app.handle().clone(), vault_of(app));
        tokio::select! {
            result = &mut running => {
                result.unwrap().expect("nothing has stopped the command");
                session.use_storage(Arc::new(vault.cloud.clone()));
                return answers;
            }
            () = cloud.has_stopped.notified() => {}
        }
        drop(cloud);
        lock(&session).await;
        let result = running.await.unwrap();
        assert!(
            matches!(result, Err(IpcError::VaultLocked(_))),
            "after {answers} answers: {result:?}"
        );
        open_again(vault, &session).await;
        let left = names_in(&vault.directory.join("staging"));
        let is_known = |name: &String| ["cache", "pending"].contains(&name.as_str());
        assert!(left.iter().all(is_known), "left in the folder: {left:?}");
        let temporary = names_in(&vault.directory.join("staging/cache"));
        assert!(temporary.is_empty(), "left in the folder: {temporary:?}");
        check().await;
    }
    unreachable!()
}

#[tokio::test(flavor = "multi_thread")]
async fn test_sync_that_a_lock_stops_anywhere_loses_nothing() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    add_file(&app, "old.txt").await;
    let sync = |app: Handle, vault| {
        tokio::spawn(async move {
            sync_to_cloud(Channel::new(|_| Ok(())), vault, app.state())
                .await
                .map(drop)
        })
    };
    sync(app.handle().clone(), vault_of(&app))
        .await
        .unwrap()
        .unwrap();
    add_file(&app, "new.txt").await;

    let stopped = stop_everywhere(&vault, &app, sync, async || {
        assert_eq!(open_all_files(&app).await, ["new.txt", "old.txt"]);
    })
    .await;

    assert!(stopped > 5, "only stopped {stopped} times");
    assert_eq!(open_all_files(&app).await, ["new.txt", "old.txt"]);
    let fetched = vault.fetch_on_second_device().await;
    let store = fetched.open_store().await;
    let root = get_or_create_root(&*store).await.unwrap();
    assert_eq!(store.list_children(root).await.unwrap().len(), 2);
    lock(&session_of(&app)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_pull_that_a_lock_stops_anywhere_loses_nothing() {
    let mut first = create_vault_on_disk(Tier::One).await;
    first.sync_with(&first.cloud).await.unwrap();
    let mut second = first.fetch_on_second_device().await;
    let from_second = app_with(&mut second);
    add_file(&from_second, "second.txt").await;
    let app = app_with(&mut first);
    add_file(&app, "first.txt").await;
    let handle = from_second.handle().clone();
    sync_to_cloud(
        Channel::new(|_| Ok(())),
        vault_of(&from_second),
        handle.state(),
    )
    .await
    .unwrap();

    let pull = |app: Handle, vault| {
        tokio::spawn(async move {
            pull_and_reconcile(Channel::new(|_| Ok(())), vault, app.state())
                .await
                .map(drop)
        })
    };
    let stopped = stop_everywhere(&first, &app, pull, async || {
        assert_eq!(open_all_files(&app).await, ["first.txt"]);
    })
    .await;

    assert!(stopped > 1, "only stopped {stopped} times");
    assert_eq!(open_all_files(&app).await, ["first.txt", "second.txt"]);
    lock(&session_of(&app)).await;
    session_of(&from_second).lock().await;
}

/// Opening and saving a file that is only in the cloud. Nothing decrypted may be left in the user's folder.
#[tokio::test(flavor = "multi_thread")]
async fn test_download_that_a_lock_stops_leaves_nothing() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    let file_id = add_file(&app, "report.txt").await;
    sync_to_cloud(Channel::new(|_| Ok(())), vault_of(&app), app.state())
        .await
        .unwrap();
    let folder = temp_dir();
    let destination = folder.path().join("report.txt");
    let downloads = vault.directory.join("staging/cache");

    let save = |_: Handle, vault| {
        let (file_id, destination) = (file_id.clone(), destination.clone());
        tokio::spawn(download_file(
            file_id,
            destination,
            Channel::new(|_| Ok(())),
            vault,
        ))
    };
    let stopped = stop_everywhere(&vault, &app, save, async || {
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    })
    .await;

    assert_eq!(stopped, 1, "there is one part to fetch");
    assert_eq!(std::fs::read(&destination).unwrap(), b"report.txt");
    assert_eq!(std::fs::read_dir(&downloads).unwrap().count(), 1);
    lock(&session_of(&app)).await;
    assert!(!downloads.exists(), "a lock removes what was downloaded");
}

/// Makes a contact, and returns its ID.
async fn add_contact(app: &App) -> String {
    let contact_id = ContactId::from_uuid(Uuid::new_v4());
    let store = session_of(app).get_metadata_store().await.unwrap();
    let contact = Contact {
        contact_id,
        display_name: DisplayName::new("Alex").unwrap(),
        email: None,
        public_key: store.get_own_public_key().await.unwrap(),
        created_at: 0,
    };
    store.insert_contact(&contact).await.unwrap();
    contact_id.to_uuid().to_string()
}

/// What is left in the cloud is encrypted, and nobody was sent the key for it.
#[tokio::test(flavor = "multi_thread")]
async fn test_sharing_and_revoking_that_a_lock_stops_anywhere_can_be_done_again() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    let file_id = add_file(&app, "report.txt").await;
    let contact_id = add_contact(&app).await;

    let share = |_: Handle, vault| {
        let (file_id, contact_id) = (file_id.clone(), contact_id.clone());
        tokio::spawn(async move { share_file(file_id, contact_id, None, vault).await.map(drop) })
    };
    let stopped = stop_everywhere(&vault, &app, share, async || {
        let shares = list_shares(app.state()).await.unwrap();
        assert!(shares.is_empty(), "nobody got a package: {shares:?}");
        assert_eq!(open_all_files(&app).await, ["report.txt"]);
    })
    .await;
    assert!(stopped > 0);
    let shares = list_shares(app.state()).await.unwrap();
    assert_eq!(shares.len(), 1);

    let check =
        |_: Handle, vault| tokio::spawn(async move { check_share_receipts(vault).await.map(drop) });
    assert!(stop_everywhere(&vault, &app, check, async || {}).await > 0);

    let share_id = shares[0].share_id.clone();
    let revoke = |_: Handle, vault| tokio::spawn(revoke_share(share_id.clone(), vault));
    let stopped = stop_everywhere(&vault, &app, revoke, async || {
        // The user must see that there is something left to do.
        assert!(!list_shares(app.state()).await.unwrap()[0].revoked);
    })
    .await;
    assert!(stopped > 0);
    assert!(list_shares(app.state()).await.unwrap()[0].revoked);
    lock(&session_of(&app)).await;
}

/// The package and the share in the list belong together. The lock comes at a different moment each time.
#[tokio::test(flavor = "multi_thread")]
async fn test_share_is_never_in_the_list_without_its_package() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    let session = session_of(&app);
    let file_id = add_file(&app, "report.txt").await;
    let contact_id = add_contact(&app).await;
    let packages = crate::platform::application_directories::data_directory();
    let packages = packages.unwrap().join("shares");

    let mut results = [0, 0];
    for delay in 0..40 {
        let share = share_file(file_id.clone(), contact_id.clone(), None, vault_of(&app));
        let share = tokio::spawn(share);
        tokio::time::sleep(Duration::from_micros(delay * 500)).await;
        lock(&session).await;
        results[usize::from(share.await.unwrap().is_ok())] += 1;
        open_again(&vault, &session).await;

        let listed = list_shares(app.state()).await.unwrap().len();
        let saved = if packages.exists() {
            names_in(&packages).len()
        } else {
            0
        };
        assert_eq!((listed, saved), (results[1], results[1]), "after {delay}");
    }
    assert!(results[0] > 0, "no lock came in time: {results:?}");
    lock(&session).await;
}

/// A second share uses the encrypted parts and the key of the first one. If that one is revoked meanwhile, both are
/// gone, and nobody could open the second share.
#[tokio::test(flavor = "multi_thread")]
async fn test_second_share_is_refused_if_the_first_one_is_revoked_meanwhile() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    let file_id = add_file(&app, "report.txt").await;
    let contact_id = add_contact(&app).await;
    let first = share_file(file_id.clone(), contact_id.clone(), None, vault_of(&app));
    let first = first.await.unwrap();
    let request = CreateShareRequest {
        file_id: file_id.parse().unwrap(),
        contact_id: ContactId::from_uuid(contact_id.parse().unwrap()),
        expires_at: None,
        now_unix_seconds: 1_700_000_000,
    };
    let handle = vault_of(&app);
    let second = handle.run(async |vault| {
        let store = vault.store().unwrap();
        prepare_share(
            request,
            &*store,
            &*store,
            &*vault.storage(),
            &vault.keys().key_encryption_key,
            vault.staging_directory(),
            None,
        )
        .await
    });
    let second = second.await.unwrap().unwrap();

    revoke_share(first.share_id, vault_of(&app)).await.unwrap();
    let saving = handle.finish(async |vault| {
        let key = &vault.keys().key_encryption_key;
        second.save(&*vault.store().unwrap(), key).await
    });
    assert!(saving.await.unwrap().is_err());

    assert_eq!(list_shares(app.state()).await.unwrap().len(), 1);
    lock(&session_of(&app)).await;
}

/// The encrypted parts can be half gone then. A new share used to refer to them, and could never be fetched.
#[tokio::test(flavor = "multi_thread")]
async fn test_file_can_be_shared_again_wherever_a_lock_stops_a_revocation() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    let session = session_of(&app);
    // It has several encrypted parts, so that only some of them can be gone.
    let folder = temp_dir();
    let source = folder.path().join("large.bin");
    std::fs::write(&source, contents_of_several_chunks()).unwrap();
    let handle = vault_of(&app);
    let added = handle
        .add_file(&source, None, "large.bin", &|_, _| {})
        .await;
    let file_id = added.unwrap().node.node_id.as_uuid().to_string();
    let contact_id = add_contact(&app).await;
    let share = async || {
        let share = share_file(file_id.clone(), contact_id.clone(), None, vault_of(&app));
        share.await.unwrap().share_id
    };
    for answers in 0.. {
        let first = share().await;
        let cloud = Arc::new(StopsAnswering::after(answers, &vault.cloud));
        session.use_storage(cloud.clone());
        let mut revocation = tokio::spawn(revoke_share(first.clone(), vault_of(&app)));
        let is_done = tokio::select! {
            result = &mut revocation => { result.unwrap().unwrap(); true }
            () = cloud.has_stopped.notified() => false,
        };
        drop(cloud);
        lock(&session).await;
        open_again(&vault, &session).await;

        let second = share().await;

        let store = session.get_metadata_store().await.unwrap();
        let second_share = store.get_share(&second).await.unwrap();
        let snapshot = store.get_file_share(&second_share.file_share_id).await;
        let snapshot = snapshot.unwrap().unwrap();
        drop(store);
        for name in snapshot.chunk_uuids {
            let path = format!("{}{name}.blob", second_share.cloud_path);
            let there = vault.cloud.look_up(std::slice::from_ref(&path)).await;
            assert!(there.unwrap()[&path].is_some(), "after {answers} answers");
        }
        if !is_done {
            revoke_share(first, vault_of(&app)).await.unwrap();
        }
        revoke_share(second, vault_of(&app)).await.unwrap();
        if is_done {
            assert!(answers > 0);
            break;
        }
    }
    lock(&session).await;
}

/// The new storage is in the database already, so the user must not be told that nothing has changed.
#[tokio::test(flavor = "multi_thread")]
async fn test_storage_that_is_changed_while_a_lock_waits_is_no_error() {
    let vault = create_vault_on_disk(Tier::One).await;
    let handle = vault.session.vault().unwrap();
    let cloud_folder = temp_dir();
    let storage = folder_as_cloud(cloud_folder.path());
    let (has_begun, begun) = tokio::sync::oneshot::channel();
    let change = tokio::spawn(async move {
        let change = handle.finish(async |vault| {
            has_begun.send(()).unwrap();
            while !vault.is_locking() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            vault.connect_storage(Some(&storage)).await
        });
        change.await
    });
    begun.await.unwrap();

    vault.session.lock().await;

    let result = change.await.unwrap();
    assert!(matches!(result, Ok(Ok(()))), "{result:?}");
}

/// The lock used to wait for the upload, which can take minutes. The password has changed already then, so the user
/// must not be told that it hasn't.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_during_the_upload_of_a_password_change_keeps_the_new_password() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.unwrap();
    let app = app_with(&mut vault);
    let session = session_of(&app);
    let text = |password: &[u8]| String::from_utf8(password.to_vec()).unwrap();
    let mut results = Vec::new();
    for answers in 0.. {
        let cloud = Arc::new(StopsAnswering::after(answers, &vault.cloud));
        session.use_storage(cloud.clone());
        let (old, new) = match results.contains(&Some(false)) {
            false => (TEST_PASSWORD, TEST_NEW_PASSWORD),
            true => break,
        };
        let change = change_password(text(old), text(new), None, None, vault_of(&app));
        let change = tokio::spawn(change);
        cloud.has_stopped.notified().await;
        drop(cloud);
        lock(&session).await;
        let result = change.await.unwrap();
        let password = if result.is_ok() { new } else { old };
        unlock_vault(password, None, &vault.header_path, &session)
            .await
            .unwrap_or_else(|error| panic!("after {answers} answers: {result:?}, {error:?}"));
        results.push(result.ok());
    }
    // It was stopped during the check, when nothing had changed, and then during the upload.
    assert_eq!(results[0], None);
    session.use_storage(Arc::new(vault.cloud.clone()));
    sync_to_cloud(Channel::new(|_| Ok(())), vault_of(&app), app.state())
        .await
        .expect("the next sync must send the rest");
    lock(&session).await;
}

/// The database works on another thread, which goes on when the command is stopped.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_waits_until_a_query_on_another_thread_has_ended() {
    let vault = create_vault_on_disk(Tier::One).await;
    let handle = vault.session.vault().unwrap();
    let (query_has_begun, begun) = tokio::sync::oneshot::channel();
    let has_ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let work = tokio::spawn({
        let has_ended = Arc::clone(&has_ended);
        async move {
            let work = handle.run(async |vault| {
                let query = vault.store().unwrap();
                let query = query.with_connection_blocking(move |_| {
                    query_has_begun.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(300));
                    has_ended.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                });
                query.await
            });
            work.await.map(drop)
        }
    });
    begun.await.unwrap();

    vault.session.lock().await;

    assert!(has_ended.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        work.await.unwrap().is_err(),
        "the command itself was stopped"
    );
}

/// Issue 58: a first sync of many files takes longer than the time until the vault locks itself. With the real rclone.
#[tokio::test(flavor = "multi_thread")]
async fn test_vault_stays_open_while_a_cloud_is_busy_and_locks_itself_after_that() {
    const TIME_LIMIT: Duration = Duration::from_secs(4);
    let vault = create_vault_on_disk(Tier::One).await;
    vault.session.lock().await;
    let session = SessionManager::with_timeout(TIME_LIMIT);
    unlock_vault(TEST_PASSWORD, None, &vault.header_path, &session)
        .await
        .unwrap();
    let mut events = session.subscribe();
    let cloud_folder = temp_dir();
    let storage = folder_as_cloud(cloud_folder.path());
    let file = cloud_folder.path().join("file");
    std::fs::write(&file, "content").unwrap();
    let connector = Connector {
        rclone_binary_path: bundled_rclone(),
        connections: session.connections(),
    };
    let handle = session.vault().unwrap();

    let started = Instant::now();
    let work = handle.run(async |_| {
        let cloud = connector.connect(&storage).unwrap();
        while started.elapsed() < TIME_LIMIT * 2 {
            cloud.upload_blob(&file, "vault/a.blob").await.unwrap();
        }
    });
    work.await.expect("the vault must stay open");

    assert_eq!(session.state().await, LifecycleState::Active);
    let locked = async { while events.recv().await.unwrap() != SessionEvent::Locked {} };
    let locked = tokio::time::timeout(Duration::from_secs(60), locked).await;
    assert!(locked.is_ok(), "the vault must lock itself after the work");
}

/// The key of a file is locked with the key of the vault, and that can change while a large file is encrypted.
#[tokio::test(flavor = "multi_thread")]
async fn test_file_that_is_added_during_a_password_change_can_be_opened() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    let folder = temp_dir();
    let source = folder.path().join("report.txt");
    std::fs::write(&source, "report").unwrap();
    let text = |password: &[u8]| String::from_utf8(password.to_vec()).unwrap();
    let handle = vault_of(&app);
    let runtime = tokio::runtime::Handle::current();
    let has_changed = std::sync::Once::new();
    // The password changes when the file has been encrypted, and before it is on the list.
    let change_password_once = |bytes_encrypted: u64, _: u64| {
        if bytes_encrypted == 0 {
            return;
        }
        has_changed.call_once(|| {
            let change = change_password(
                text(TEST_PASSWORD),
                text(TEST_NEW_PASSWORD),
                None,
                None,
                handle.clone(),
            );
            let changed = tokio::task::block_in_place(|| runtime.block_on(change));
            changed.expect("the password must change");
        });
    };

    let vault_of_the_file = vault_of(&app);
    let added = vault_of_the_file.add_file(&source, None, "report.txt", &change_password_once);

    added.await.expect("the file must be added");
    assert!(has_changed.is_completed());
    assert_eq!(open_all_files(&app).await, ["report.txt"]);
    // It must also survive the next change, and an unlock.
    let change = change_password(
        text(TEST_NEW_PASSWORD),
        text(TEST_PASSWORD),
        None,
        None,
        vault_of(&app),
    );
    change.await.unwrap();
    lock(&session_of(&app)).await;
    open_again(&vault, &session_of(&app)).await;
    assert_eq!(open_all_files(&app).await, ["report.txt"]);
    lock(&session_of(&app)).await;
}

/// A pull replaces the database. The file used to be saved in the old one, without an error (issue 54).
#[tokio::test(flavor = "multi_thread")]
async fn test_file_that_is_added_during_a_pull_is_in_the_vault() {
    let mut first = create_vault_on_disk(Tier::One).await;
    first.sync_with(&first.cloud).await.unwrap();
    // Both devices make a top folder of their own.
    let mut second = first.fetch_on_second_device().await;
    let from_second = app_with(&mut second);
    add_file(&from_second, "second.txt").await;
    let on_second = from_second.handle().clone();
    let sync = sync_to_cloud(
        Channel::new(|_| Ok(())),
        vault_of(&from_second),
        on_second.state(),
    );
    sync.await.unwrap();
    session_of(&from_second).lock().await;

    let app = app_with(&mut first);
    let folder = temp_dir();
    let source = folder.path().join("report.txt");
    std::fs::write(&source, "report").unwrap();
    let handle = app.handle().clone();
    let runtime = tokio::runtime::Handle::current();
    let was_pulled = std::sync::Once::new();
    let pull_once = |bytes_encrypted: u64, _: u64| {
        if bytes_encrypted == 0 {
            return;
        }
        was_pulled.call_once(|| {
            let vault = vault_of(&handle);
            let pull = pull_and_reconcile(Channel::new(|_| Ok(())), vault, handle.state());
            tokio::task::block_in_place(|| runtime.block_on(pull)).unwrap();
        });
    };
    let vault_of_the_file = vault_of(&app);
    let added = vault_of_the_file.add_file(&source, None, "report.txt", &pull_once);

    added.await.expect("the file must be added");
    assert!(was_pulled.is_completed());
    assert_eq!(open_all_files(&app).await, ["report.txt", "second.txt"]);
    lock(&session_of(&app)).await;
}

/// The first files of a vault each made a top folder, and only the files in one of them were shown (issue 142).
#[tokio::test(flavor = "multi_thread")]
async fn test_first_files_that_are_added_at_the_same_moment_are_all_in_the_vault() {
    let mut vault = create_vault_on_disk(Tier::One).await;
    let app = app_with(&mut vault);
    let folder = temp_dir();
    let names: Vec<String> = (0..8).map(|number| format!("{number}.txt")).collect();

    let added = names.iter().map(|name| {
        let (source, handle) = (folder.path().join(name), vault_of(&app));
        std::fs::write(&source, name).unwrap();
        async move { handle.add_file(&source, None, name, &|_, _| {}).await }
    });
    for added in futures_util::future::join_all(added).await {
        added.unwrap();
    }

    assert_eq!(open_all_files(&app).await, names);
    lock(&session_of(&app)).await;
}

/// The login is in the memory of rclone. The vault has the last reference to its connection when nothing uses it.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_waits_until_an_unused_rclone_has_ended() {
    let vault = create_vault_on_disk(Tier::One).await;
    let cloud_folder = temp_dir();
    let connector = Connector {
        rclone_binary_path: bundled_rclone(),
        connections: vault.session.connections(),
    };
    let storage = folder_as_cloud(cloud_folder.path());
    let connection = connector.connect(&storage).unwrap();
    let address = connection.address_of_rclone().await.unwrap();
    let address = address.trim_start_matches("http://").trim_end_matches('/');
    assert!(std::net::TcpStream::connect(address).is_ok());
    vault.session.use_storage(connection);

    vault.session.lock().await;

    let answer = std::net::TcpStream::connect(address);
    assert!(answer.is_err(), "rclone still has the login");
}
