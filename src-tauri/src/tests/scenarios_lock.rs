//! Scenario tests: the vault is locked while something is still working on it, and opened again.
//!
//! Opening a vault removes the encrypted parts that aren't on the list of files. So nothing that began
//! before the lock may put a file on the list afterwards: its parts are gone then.

use super::vault_of;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context, Waker};
use std::time::Duration;

use tauri::Manager as _;
use tauri::ipc::Channel;
use tauri::test::MockRuntime;

use crate::auth::ceremonies::test_support::*;
use crate::auth::ceremonies::unlock_vault;
use crate::auth::session::VaultFilesError;
use crate::auth::{AuthenticationError, LifecycleState, SessionEvent, SessionManager, Tier};
use crate::crypto::SqlcipherKey;
use crate::storage::MetadataStore as _;
use crate::storage::sqlcipher::open_sqlcipher;
use crate::storage::vault_ops::get_or_create_root;
use crate::ui::error::IpcError;
use crate::ui::file_commands::{get_file_content, upload_file};
use crate::ui::state::AppState;

use crate::ui::types::UploadFileResponse;

/// An app with an open vault, whose commands can be called.
struct OpenApp {
    app: tauri::App<MockRuntime>,
    vault: VaultOnDisk,
}

impl OpenApp {
    async fn create() -> Self {
        Self::create_with(test_session_manager()).await
    }

    async fn create_with(session: SessionManager) -> Self {
        let vault = create_vault_on_disk(Tier::One).await;
        vault.session.lock().await;
        unlock_vault(TEST_PASSWORD, None, &vault.header_path, &session)
            .await
            .expect("the vault must open");
        let mut state = AppState::construct_default();
        state.session_manager = Arc::new(session);
        let app = tauri::test::mock_app();
        app.manage(state);
        Self { app, vault }
    }

    fn state(&self) -> tauri::State<'_, AppState> {
        self.app.state()
    }

    /// Opens the vault again after a lock, as `authenticate` does.
    async fn unlock(&self) {
        let session = &self.state().session_manager;
        unlock_vault(TEST_PASSWORD, None, &self.vault.header_path, session)
            .await
            .expect("the vault must open again");
    }

    /// Returns the names of the files on the list, after checking that each of them can be opened.
    async fn open_all_files(&self) -> Vec<String> {
        let store = self.state().session_manager.get_metadata_store().await;
        let store = store.expect("the vault must be open");
        let root = get_or_create_root(&*store).await.unwrap();
        let mut names = Vec::new();
        for file in store.list_children(root).await.unwrap() {
            let id = file.node_id.as_uuid().to_string();
            let content = get_file_content(id, Channel::new(|_| Ok(())), vault_of(&self.app)).await;
            assert!(
                content.is_ok(),
                "{} can't be opened: {content:?}",
                file.name
            );
            names.push(file.name);
        }
        names
    }
}

async fn sqlcipher_key(session: &SessionManager) -> SqlcipherKey {
    session
        .with_sqlcipher_key(SqlcipherKey::from_slice)
        .await
        .unwrap()
}

async fn pack_small_files(session: &SessionManager) -> Result<(), VaultFilesError> {
    let vault = session.vault()?;
    vault
        .run(async |vault| vault.pack_small_files().await)
        .await?
}

/// Adds `source` to the top of the vault. `on_progress` gets the bytes that are encrypted.
async fn add_file(
    app: tauri::AppHandle<MockRuntime>,
    source: std::path::PathBuf,
    on_progress: impl Fn(u64) + Send + Sync + 'static,
) -> Result<UploadFileResponse, IpcError> {
    let progress = Channel::new(move |message| {
        let update: serde_json::Value = message.deserialize()?;
        on_progress(update["bytesProcessed"].as_u64().unwrap());
        Ok(())
    });
    let name = source.file_name().unwrap().to_str().unwrap().to_owned();
    upload_file(source, name, progress, vault_of(&app), app.state()).await
}

/// Adds a file with four parts. `on_part` is called after each part.
async fn add_large_file(
    app: tauri::AppHandle<MockRuntime>,
    source: std::path::PathBuf,
    on_part: impl Fn() + Send + Sync + 'static,
) -> Result<UploadFileResponse, IpcError> {
    let encrypted = AtomicU64::new(0);
    let on_progress = move |bytes| {
        if encrypted.swap(bytes, Ordering::SeqCst) < bytes {
            on_part();
        }
    };
    add_file(app, source, on_progress).await
}

fn write_large_file(directory: &Path) -> std::path::PathBuf {
    let source = directory.join("large.bin");
    std::fs::write(&source, vec![7u8; 4 * TEST_CHUNK_SIZE_BYTES as usize]).unwrap();
    source
}

/// Locks the vault, and lets the other work go on when the lock is done or waits for it.
async fn lock_during_work(app: &OpenApp, go_on_after_unlock: impl FnOnce()) {
    let session = Arc::clone(&app.state().session_manager);
    let mut lock = tokio::spawn(async move { session.lock().await });
    if tokio::time::timeout(Duration::from_millis(300), &mut lock)
        .await
        .is_ok()
    {
        app.unlock().await;
        go_on_after_unlock();
    } else {
        go_on_after_unlock();
        lock.await.unwrap();
        app.unlock().await;
    }
}

/// Encrypting a large file takes a while, so it is easy to lock the vault meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_stops_a_file_that_is_being_encrypted() {
    let app = OpenApp::create().await;
    let directory = temp_dir();
    let source = write_large_file(directory.path());
    let (part_is_done, parts) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let may_go_on = std::sync::Mutex::new(may_go_on);
    let upload = tokio::spawn(add_large_file(
        app.app.handle().clone(),
        source,
        move || {
            let _ = part_is_done.send(());
            // Ends with an error once `go_on` is dropped.
            let _ = may_go_on.lock().unwrap().recv();
        },
    ));
    let parts = tokio::task::spawn_blocking(move || {
        parts.recv().unwrap();
        parts
    });
    let _parts = parts.await.unwrap();

    lock_during_work(&app, move || drop(go_on)).await;

    let result = upload.await.unwrap();
    let files = app.open_all_files().await;
    app.state().session_manager.lock().await;
    // The window tells the user by this error that the file is missing.
    assert!(
        matches!(result, Err(IpcError::VaultLocked(_))),
        "{result:?}"
    );
    assert!(files.is_empty(), "{files:?}");
}

/// The last step puts the file on the list, on another thread that goes on when the upload is stopped.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_waits_until_an_added_file_is_on_the_list() {
    let app = OpenApp::create().await;
    let directory = temp_dir();
    let source = write_large_file(directory.path());
    let store = app.state().session_manager.get_metadata_store().await;
    let store = store.unwrap();
    let (part_is_done, parts) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let may_go_on = std::sync::Mutex::new(may_go_on);
    let upload = tokio::spawn(add_large_file(
        app.app.handle().clone(),
        source,
        move || {
            let _ = part_is_done.send(());
            let _ = may_go_on.lock().unwrap().recv();
        },
    ));
    let next_part = move || {
        parts.recv().unwrap();
        parts
    };
    let parts = tokio::task::spawn_blocking(next_part).await.unwrap();
    // A long query of another command, so that the last step has to wait.
    let (query_has_begun, begun) = tokio::sync::oneshot::channel();
    let (end_query, query_may_end) = mpsc::channel::<()>();
    let query = tokio::spawn(async move {
        let query = store.with_connection_blocking(move |_| {
            query_has_begun.send(()).unwrap();
            let _ = query_may_end.recv();
            Ok(())
        });
        query.await
    });
    begun.await.unwrap();
    drop(go_on);
    tokio::task::spawn_blocking(move || (1..4).for_each(|_| parts.recv().unwrap()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    lock_during_work(&app, move || drop(end_query)).await;

    query.await.unwrap().unwrap();
    let result = upload.await.unwrap();
    // A step that nothing waited for may still be running.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let files = app.open_all_files().await;
    app.state().session_manager.lock().await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(files, ["large.bin"]);
}

/// The lock waits for the blob that is being packed, but not for all others: there can be thousands.
#[tokio::test(flavor = "multi_thread")]
async fn test_lock_stops_packing_after_the_current_blob_and_no_file_is_lost() {
    let app = OpenApp::create().await;
    let session = Arc::clone(&app.state().session_manager);
    let other_program = open_sqlcipher(&app.vault.vault_db_path, &sqlcipher_key(&session).await);
    let other_program = other_program.unwrap();
    let enable_packing =
        "UPDATE manifest_meta SET value = 'true' WHERE key = 'epoch_buffer_enabled'";
    other_program.execute_batch(enable_packing).unwrap();
    let directory = temp_dir();
    // Two of them fit in a blob.
    let names = ["first.txt", "second.txt", "third.txt"];
    for name in names {
        let source = directory.path().join(name);
        std::fs::write(&source, vec![5; 60_000]).unwrap();
        let added = vault_of(&app.app)
            .add_file(&source, None, name, &|_, _| {})
            .await;
        added.unwrap();
    }
    // Nothing can be saved in the database until this ends. SQLite waits five seconds for it.
    other_program.execute_batch("BEGIN IMMEDIATE").unwrap();
    let packing = tokio::spawn({
        let session = Arc::clone(&session);
        async move { pack_small_files(&session).await }
    });
    // The blob file appears before it is written and before it is saved in the database. A lock that
    // comes then has nothing to wait for. So wait until the save has the database, which only it uses
    // after the file is there.
    let pending = app.vault.directory.join("staging/pending");
    let store = session.get_metadata_store().await.unwrap();
    while std::fs::read_dir(&pending).unwrap().count() == 0 || !store.is_in_use() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The lock would wait for this too.
    drop(store);

    let mut lock = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.lock().await }
    });
    let waited = tokio::time::timeout(Duration::from_millis(300), &mut lock).await;
    assert!(waited.is_err(), "the blob isn't on the list yet");
    drop(other_program);
    lock.await.unwrap();
    assert!(packing.await.unwrap().is_err(), "the second blob must wait");

    app.unlock().await;
    let store = session.get_metadata_store().await.unwrap();
    let waiting = store.get_epoch_buffer_node_ids().await.unwrap();
    drop(store);
    assert_eq!(waiting.len(), 1);
    pack_small_files(&session).await.unwrap();
    let mut files = app.open_all_files().await;
    files.sort();
    session.lock().await;
    assert_eq!(files, names);
}

/// Moves the paused clock, also from code that can't wait.
fn advance_clock(duration: Duration) {
    let advance = std::pin::pin!(tokio::time::advance(duration));
    let _ = advance.poll(&mut Context::from_waker(Waker::noop()));
}

/// A large file can take longer than the time after which the vault locks itself. That must not stop it, and
/// must not lock the vault as soon as the file is done, before the next file of a folder.
#[tokio::test(start_paused = true)]
async fn test_automatic_lock_waits_for_an_upload_and_its_time_starts_again() {
    const TIME_LIMIT: Duration = Duration::from_secs(60);
    let app = OpenApp::create_with(SessionManager::with_timeout(TIME_LIMIT)).await;
    let mut events = app.state().session_manager.subscribe();
    let directory = temp_dir();
    let source = write_large_file(directory.path());

    let time_for_a_part = TIME_LIMIT * 2 / 3;
    let result = add_large_file(app.app.handle().clone(), source, move || {
        advance_clock(time_for_a_part)
    })
    .await;
    let end_of_upload = tokio::time::Instant::now();

    assert!(result.is_ok(), "{result:?}");
    let locked = async { while !matches!(events.recv().await, Ok(SessionEvent::Locked)) {} };
    let locked = tokio::time::timeout(TIME_LIMIT * 2, locked).await;
    assert!(locked.is_ok(), "the vault must still lock itself");
    let time_until_lock = end_of_upload.elapsed();
    assert!(time_until_lock > TIME_LIMIT / 4, "{time_until_lock:?}");
}

/// A photo is read completely before its first part is made. On a slow drive that can take longer than the time
/// limit. The vault may not lock while data still arrives, or the photo could never be added.
#[tokio::test(start_paused = true)]
async fn test_automatic_lock_waits_while_a_photo_is_read() {
    const TIME_LIMIT: Duration = Duration::from_secs(60);
    let app = OpenApp::create_with(SessionManager::with_timeout(TIME_LIMIT)).await;
    let directory = temp_dir();
    let source = directory.path().join("photo.png");
    let mut photo = b"\x89PNG\r\n\x1a\n".to_vec();
    photo.resize(9 * 1024 * 1024, 7);
    std::fs::write(&source, photo).unwrap();

    let pieces = Arc::new(AtomicU64::new(0));
    let result = add_file(app.app.handle().clone(), source, {
        let pieces = Arc::clone(&pieces);
        move |encrypted| {
            if encrypted == 0 {
                pieces.fetch_add(1, Ordering::SeqCst);
                advance_clock(TIME_LIMIT * 2 / 3);
            }
        }
    })
    .await;

    app.state().session_manager.lock().await;
    let pieces = pieces.load(Ordering::SeqCst);
    assert!(pieces > 3, "only {pieces} pieces were reported");
    assert!(result.is_ok(), "{result:?}");
}

/// Reading a file can take forever without an error, for example from a network drive that is gone. The vault
/// must not stay open because of that.
#[tokio::test(start_paused = true)]
async fn test_automatic_lock_stops_an_upload_that_stands_still() {
    const TIME_LIMIT: Duration = Duration::from_secs(60);
    let app = OpenApp::create_with(SessionManager::with_timeout(TIME_LIMIT)).await;
    let session = Arc::clone(&app.state().session_manager);
    let directory = temp_dir();
    let source = write_large_file(directory.path());
    let store = session.get_metadata_store().await.unwrap();
    let folder = get_or_create_root(&*store).await.unwrap();
    // The encryption first reads the size of the parts from the database. A query that never ends stops it
    // there, which works the same on all systems.
    let (query_has_begun, begun) = tokio::sync::oneshot::channel();
    let (end_query, query_may_end) = mpsc::channel::<()>();
    let query = tokio::spawn(async move {
        let query = store.with_connection_blocking(move |_| {
            query_has_begun.send(()).unwrap();
            let _ = query_may_end.recv();
            Ok(())
        });
        query.await
    });
    begun.await.unwrap();
    let upload = tokio::spawn({
        let session = Arc::clone(&session);
        async move {
            let vault = session.vault().unwrap();
            let added = vault.add_file(&source, Some(folder), "large.bin", &|_, _| {});
            added.await
        }
    });

    for _ in 0..12 {
        tokio::time::advance(TIME_LIMIT / 4).await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    assert!(session.vault().is_err(), "the lock must have begun");
    let result = timeout_of_the_test(upload).await.unwrap();
    let is_stopped = matches!(
        result,
        Err(VaultFilesError::Session(
            AuthenticationError::SessionNotActive
        ))
    );
    assert!(is_stopped, "{result:?}");
    // Only the query still uses the vault, and the lock waits for that.
    assert_eq!(session.state().await, LifecycleState::Active);
    drop(end_query);
    query.await.unwrap().unwrap();
    session.lock().await;
    assert_eq!(session.state().await, LifecycleState::Expired);
}

async fn timeout_of_the_test<T>(work: impl Future<Output = T>) -> T {
    let ended = tokio::time::timeout(Duration::from_secs(1), work).await;
    ended.expect("the work must have ended")
}
