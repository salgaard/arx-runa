//! Scenario tests: a vault is fetched from its storage, while a copy of it is still on this computer (Use
//! Case 2 — Cross-Device Access).
//!
//! The app doesn't show a vault without a readable header, so the user fetches it again. But its database can
//! have files that are nowhere else. They may never get lost, whatever the user types and wherever it stops.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tauri::Manager;

use super::scenarios_key_change::{change_test_password, set_up_test_recovery, undo_the_last_step};
use super::scenarios_simultaneous_sync::{
    add_file, assert_synced_files, files, open_all_files, root_of,
};
use super::scenarios_two_devices::{assert_unchanged, contents_of};
use crate::auth::ceremonies::test_support::*;
use crate::auth::{
    Argon2MigrationIntent, AuthenticationError, CopyOnThisComputer, FileKeySource,
    RecoverVaultRequest, RecoverWithPhraseRequest, Tier, VaultLocation, recover_vault,
    recover_with_phrase,
};
use crate::storage::cloud::mock::CloudTransportErrorKind;
use crate::storage::cloud::{MANIFEST_BACKUP_BLOB_NAME, SyncError};
use crate::storage::prepare_vault_storage;
use crate::ui::auth_commands::delete_vault;
use crate::ui::state::AppState;

/// What the user types to fetch the vault.
enum Login<'a> {
    Password(&'a [u8]),
    /// The vault gets [`TEST_NEW_PASSWORD`], and a key file at this place if it needs one.
    Phrase(&'a str, Option<PathBuf>),
}

/// Fetches the vault from the cloud, and prepares its folder as the app does. `vault` is open after that.
async fn fetch(
    vault: &mut VaultOnDisk,
    login: Login<'_>,
) -> Result<CopyOnThisComputer, AuthenticationError> {
    let session = test_session_manager();
    let vault_db_path = vault.vault_db_path.clone();
    let recovered = match login {
        Login::Password(password_bytes) => {
            let key_source = vault.key_file_path.clone().map(FileKeySource::new);
            let request = RecoverVaultRequest {
                password_bytes,
                key_source: key_source.as_ref().map(|source| source as _),
                vault_db_path,
                vault_header: None,
            };
            recover_vault(request, &session, &vault.cloud).await?
        }
        Login::Phrase(phrase, new_key_file_path) => {
            let request = RecoverWithPhraseRequest {
                phrase: phrase.as_bytes(),
                vault_db_path,
                new_password_bytes: TEST_NEW_PASSWORD,
                new_key_file_path,
                argon2_params: test_parameters(),
                argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
                vault_location: VaultLocation::Storage(None),
            };
            recover_with_phrase(request, &session, &vault.cloud).await?
        }
    };
    assert_eq!(recovered.vault_id, vault.vault_id);
    assert_eq!(recovered.header, vault.saved_header());
    vault.session = session;
    prepare_vault_storage(&*vault.open_store().await, &vault.directory.join("staging"))
        .await
        .expect("the folder must be prepared");
    Ok(recovered.copy_on_this_computer)
}

/// Returns every file in a folder with its contents.
fn contents_of_folder(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut contents = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(next).expect("the folder must be there") {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.strip_prefix(folder).unwrap().to_path_buf();
                contents.insert(name, std::fs::read(&path).unwrap());
            }
        }
    }
    contents
}

fn replaced_vaults_folder(vault: &VaultOnDisk) -> PathBuf {
    vault.directory.with_file_name("replaced-vaults")
}

/// The folders where copies of this vault are kept. They are removed when the value is dropped.
struct KeptCopies(Vec<PathBuf>);

impl KeptCopies {
    fn of(vault: &VaultOnDisk) -> Self {
        let vault_id = vault.vault_id.to_uuid().to_string();
        let copies = std::fs::read_dir(replaced_vaults_folder(vault))
            .into_iter()
            .flatten();
        Self(
            copies
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    name.starts_with(&vault_id)
                })
                .collect(),
        )
    }
}

impl Drop for KeptCopies {
    fn drop(&mut self) {
        for copy in &self.0 {
            let _ = std::fs::remove_dir_all(copy);
        }
    }
}

/// Creates a vault with a file in the cloud and one that waits to be uploaded, and locks it.
async fn create_vault_with_waiting_file(tier: Tier) -> VaultOnDisk {
    let vault = create_vault_on_disk(tier).await;
    let root = root_of(&vault).await;
    add_file(&vault, root, "synced.txt").await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    add_file(&vault, root, "waiting.txt").await;
    vault.session.lock().await;
    vault
}

/// A key change sends a list with a file that still waits on this computer. Then the database is damaged, and
/// the header gets lost.
async fn create_damaged_vault_with_a_waiting_file_on_the_list() -> VaultOnDisk {
    let vault = create_vault_on_disk(Tier::One).await;
    let root = root_of(&vault).await;
    add_file(&vault, root, "waiting.txt").await;
    let changed = change_test_password(&vault, &vault.cloud, None).await;
    assert!(matches!(changed, Ok(true)), "{changed:?}");
    vault.session.lock().await;
    std::fs::remove_file(&vault.header_path).unwrap();
    std::fs::write(&vault.vault_db_path, b"a damaged database").unwrap();
    vault
}

/// Returns where the only blob is that waits for upload.
fn waiting_blob(vault: &VaultOnDisk) -> PathBuf {
    let pending = vault.directory.join("staging").join("pending");
    let mut blobs = std::fs::read_dir(pending).unwrap();
    let blob = blobs.next().expect("a waiting blob").unwrap().path();
    assert!(blobs.next().is_none());
    blob
}

fn both_files() -> BTreeMap<String, String> {
    files([("synced.txt", "synced.txt"), ("waiting.txt", "waiting.txt")])
}

/// Changes the password on another device, and syncs it.
async fn change_password_elsewhere(first: &VaultOnDisk) {
    let second = first.fetch_on_second_device().await;
    let changed = change_test_password(&second, &second.cloud, None).await;
    assert!(matches!(changed, Ok(true)), "{changed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_after_the_header_got_lost_keeps_the_waiting_file() {
    let _lock = ceremony_lock().await;
    for tier in [Tier::One, Tier::Two] {
        let mut vault = create_vault_with_waiting_file(tier).await;
        std::fs::remove_file(&vault.header_path).unwrap();

        let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

        assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Used);
        assert_eq!(open_all_files(&vault).await, both_files());
        assert_synced_files(&vault, both_files()).await;
    }
}

/// Without this, the vault could neither be opened nor fetched.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_a_damaged_header_keeps_the_waiting_file() {
    let _lock = ceremony_lock().await;
    for damaged in ["", "{\"vault_id\": \"half a he"] {
        let mut vault = create_vault_with_waiting_file(Tier::One).await;
        std::fs::write(&vault.header_path, damaged).unwrap();

        let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

        assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Used);
        assert_eq!(open_all_files(&vault).await, both_files());
        vault.session.lock().await;
        let session = vault.unlock(TEST_PASSWORD, None).await;
        session.expect("the vault must open with the header that was put back");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_a_wrong_password_or_phrase_changes_nothing() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::One).await;
    set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.expect("sync");
    let root = root_of(&vault).await;
    add_file(&vault, root, "waiting.txt").await;
    vault.session.lock().await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let before = contents_of_folder(&vault.directory);
    let other_phrase = bip39::Mnemonic::from_entropy(&[7; 32]).unwrap().to_string();

    for login in [
        Login::Password(TEST_WRONG_PASSWORD),
        Login::Phrase(&other_phrase, None),
    ] {
        let result = fetch(&mut vault, login).await;

        assert!(
            matches!(result, Err(AuthenticationError::InvalidCredentials)),
            "{result:?}"
        );
        assert_eq!(contents_of_folder(&vault.directory), before);
        assert!(KeptCopies::of(&vault).0.is_empty());
    }
}

/// The connection breaks after the header has arrived.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_that_loses_the_connection_changes_nothing() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_with_waiting_file(Tier::One).await;
    change_password_elsewhere(&vault).await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let before = contents_of_folder(&vault.directory);
    vault
        .cloud
        .inject_failure(MANIFEST_BACKUP_BLOB_NAME, CloudTransportErrorKind::Timeout)
        .await;

    let result = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    assert!(
        matches!(result, Err(AuthenticationError::StorageUnreachable)),
        "{result:?}"
    );
    assert_eq!(contents_of_folder(&vault.directory), before);
    assert!(KeptCopies::of(&vault).0.is_empty());
}

/// The database has the old keys, and nothing on this computer knows their salt any more. It can only be
/// opened with an old header, for example from a backup, so it must stay complete.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_keeps_a_copy_that_has_other_keys() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_with_waiting_file(Tier::One).await;
    let old_header = vault.saved_header();
    change_password_elsewhere(&vault).await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let before = contents_of_folder(&vault.directory);

    let copy = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    let kept = KeptCopies::of(&vault);
    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
    assert_eq!(kept.0.len(), 1);
    assert_eq!(contents_of_folder(&kept.0[0]), before);
    let synced = files([("synced.txt", "synced.txt")]);
    assert_eq!(open_all_files(&vault).await, synced);

    // With the old header, the kept copy is a complete vault again.
    vault.session.lock().await;
    std::fs::remove_dir_all(&vault.directory).unwrap();
    std::fs::rename(&kept.0[0], &vault.directory).unwrap();
    let json = serde_json::to_vec(&old_header).unwrap();
    std::fs::write(&vault.header_path, json).unwrap();
    vault.session = vault.unlock(TEST_PASSWORD, None).await.expect("unlock");
    assert_eq!(open_all_files(&vault).await, both_files());
}

/// The key fits, but the app can't open such a database. With the header back in its place, the vault could
/// be neither opened nor fetched.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_puts_a_damaged_database_aside() {
    let _lock = ceremony_lock().await;
    let empty = |_: Vec<u8>| Vec::new();
    let damaged = |mut database: Vec<u8>| {
        database[5 * 4096 + 100] ^= 0xff;
        database
    };
    for damage in [&empty as &dyn Fn(Vec<u8>) -> Vec<u8>, &damaged] {
        for with_phrase in [false, true] {
            let mut vault = create_vault_on_disk(Tier::One).await;
            let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
            add_file(&vault, root_of(&vault).await, "synced.txt").await;
            vault.sync_with(&vault.cloud).await.expect("sync");
            vault.session.lock().await;
            std::fs::remove_file(&vault.header_path).unwrap();
            let database = std::fs::read(&vault.vault_db_path).unwrap();
            std::fs::write(&vault.vault_db_path, damage(database)).unwrap();
            let before = contents_of_folder(&vault.directory);
            let login = if with_phrase {
                Login::Phrase(&phrase, None)
            } else {
                Login::Password(TEST_PASSWORD)
            };

            let copy = fetch(&mut vault, login).await;

            let kept = KeptCopies::of(&vault);
            assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
            assert_eq!(contents_of_folder(&kept.0[0]), before);
            let synced = files([("synced.txt", "synced.txt")]);
            assert_eq!(open_all_files(&vault).await, synced);
        }
    }
}

/// A key change sends a list with files that still wait on this computer. Only the database is damaged, so
/// those files are on the list that is fetched, and next to the database that is put aside.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_that_puts_a_copy_aside_brings_the_waiting_files_on_the_list() {
    let _lock = ceremony_lock().await;
    let mut vault = create_damaged_vault_with_a_waiting_file_on_the_list().await;
    let before = contents_of_folder(&vault.directory);

    let copy = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    let kept = KeptCopies::of(&vault);
    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&vault).await, waiting);
    vault.sync_with(&vault.cloud).await.expect("sync");
    assert_eq!(contents_of_folder(&kept.0[0]), before);
}

/// Another program uses a file that has to come along. Without it, the vault would open with a file on the
/// list that is nowhere.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_while_another_program_uses_a_waiting_file_changes_nothing() {
    const NOTHING: u32 = 0;
    let _lock = ceremony_lock().await;
    let mut vault = create_damaged_vault_with_a_waiting_file_on_the_list().await;
    let before = contents_of_folder(&vault.directory);
    let other_program = hold_open(&waiting_blob(&vault), NOTHING);

    let result = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    drop(other_program);
    assert!(
        matches!(result, Err(AuthenticationError::VaultFilesInUse)),
        "{result:?}"
    );
    assert_eq!(contents_of_folder(&vault.directory), before);
    assert!(KeptCopies::of(&vault).0.is_empty());
}

/// Windows doesn't move a folder with an open file. The key file for the new keys is then of no use, and the
/// next try would refuse to replace it.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_that_can_not_put_the_copy_aside_removes_the_new_key_file() {
    const READ: u32 = 1;
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::Two).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.expect("sync");
    vault.session.lock().await;
    std::fs::remove_file(&vault.header_path).unwrap();
    std::fs::write(&vault.vault_db_path, b"a damaged database").unwrap();
    let open_file = vault.directory.join("notes.txt");
    std::fs::write(&open_file, b"notes").unwrap();
    let before = contents_of_folder(&vault.directory);
    let other_program = hold_open(&open_file, READ);
    let new_key_file = vault.key_drive.join("new.key");
    let login = || Login::Phrase(&phrase, Some(new_key_file.clone()));

    let result = fetch(&mut vault, login()).await;

    drop(other_program);
    assert!(
        matches!(result, Err(AuthenticationError::VaultFilesInUse)),
        "{result:?}"
    );
    assert_eq!(contents_of_folder(&vault.directory), before);
    assert!(!new_key_file.exists());
    let copy = fetch(&mut vault, login()).await;
    let _kept = KeptCopies::of(&vault);
    assert_eq!(copy.expect("the next try"), CopyOnThisComputer::Kept);
    assert!(new_key_file.exists());
}

/// Some drives can't give a file a second name, and Windows stops at 1024 names.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_copies_a_waiting_file_that_can_not_get_another_name() {
    let _lock = ceremony_lock().await;
    let mut vault = create_damaged_vault_with_a_waiting_file_on_the_list().await;
    let names = tempfile::tempdir().unwrap();
    let blob = waiting_blob(&vault);
    let mut count = 0;
    while std::fs::hard_link(&blob, names.path().join(count.to_string())).is_ok() {
        count += 1;
    }

    let copy = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    let _kept = KeptCopies::of(&vault);
    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&vault).await, waiting);
}

/// The folder has to move, and the vault can't be unlocked without the key file in it. So the user must move
/// that first.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_key_file_in_a_folder_that_has_to_move_changes_nothing() {
    let _lock = ceremony_lock().await;
    // Windows and macOS find a file whatever its case, so the same folder can have several spellings.
    for has_other_spelling in [false, cfg!(windows)] {
        let mut vault = create_vault_with_waiting_file(Tier::Two).await;
        let on_the_drive = vault.key_file_path.clone().unwrap();
        let in_the_folder = vault.directory.join("arx-runa.key");
        std::fs::rename(&on_the_drive, &in_the_folder).unwrap();
        vault.key_file_path = Some(if has_other_spelling {
            in_the_folder.to_str().unwrap().to_uppercase().into()
        } else {
            in_the_folder.clone()
        });
        std::fs::remove_file(&vault.header_path).unwrap();
        std::fs::write(&vault.vault_db_path, b"a damaged database").unwrap();
        let before = contents_of_folder(&vault.directory);

        let result = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

        assert!(
            matches!(result, Err(AuthenticationError::KeyFileMustMove)),
            "{result:?}"
        );
        assert_eq!(contents_of_folder(&vault.directory), before);
        assert!(KeptCopies::of(&vault).0.is_empty());
        std::fs::rename(&in_the_folder, &on_the_drive).unwrap();
        vault.key_file_path = Some(on_the_drive);
        let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;
        let _kept = KeptCopies::of(&vault);
        assert_eq!(copy.expect("the next try"), CopyOnThisComputer::Kept);
    }
}

/// Nothing has to move when only the header was missing.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_key_file_in_the_folder_puts_a_lost_header_back() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_with_waiting_file(Tier::Two).await;
    let in_the_folder = vault.directory.join("arx-runa.key");
    std::fs::rename(vault.key_file_path.as_ref().unwrap(), &in_the_folder).unwrap();
    vault.key_file_path = Some(in_the_folder);
    std::fs::remove_file(&vault.header_path).unwrap();

    let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Used);
    assert_eq!(open_all_files(&vault).await, both_files());
}

/// A new key file can't be saved where folders move, not even in one that doesn't have to.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_and_a_new_key_file_in_the_folder_changes_nothing() {
    let _lock = ceremony_lock().await;
    for is_damaged in [true, false] {
        let mut vault = create_vault_on_disk(Tier::Two).await;
        let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
        vault.sync_with(&vault.cloud).await.expect("sync");
        vault.session.lock().await;
        std::fs::remove_file(&vault.header_path).unwrap();
        if is_damaged {
            std::fs::write(&vault.vault_db_path, b"a damaged database").unwrap();
        }
        let keys = vault.directory.join("keys");
        std::fs::create_dir(&keys).unwrap();
        let before = contents_of_folder(&vault.directory);

        let result = fetch(
            &mut vault,
            Login::Phrase(&phrase, Some(keys.join("arx-runa.key"))),
        )
        .await;

        assert!(
            matches!(result, Err(AuthenticationError::NewKeyFileInVaultsFolder)),
            "{result:?}"
        );
        assert_eq!(contents_of_folder(&vault.directory), before);
        assert!(KeptCopies::of(&vault).0.is_empty());
    }
}

/// A power cut can leave half a blob on the computer after the whole one was uploaded. The next sync would
/// send it over the good one. A failing disk can have one that can never be read, and that may not stop
/// every fetch.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_that_puts_a_copy_aside_does_not_bring_a_damaged_blob() {
    let _lock = ceremony_lock().await;
    for can_be_read in [true, false] {
        let mut vault = create_vault_on_disk(Tier::One).await;
        let root = root_of(&vault).await;
        add_file(&vault, root, "synced.txt").await;
        vault.sync_with(&vault.cloud).await.expect("sync");
        let store = vault.session.get_metadata_store().await.unwrap();
        let blob_names = store.list_all_blob_names().await.unwrap();
        drop(store);
        vault.session.lock().await;
        let pending = vault.directory.join("staging").join("pending");
        for blob_name in &blob_names {
            let blob = pending.join(format!("{blob_name}.blob"));
            if can_be_read {
                std::fs::write(blob, b"half a blob").unwrap();
            } else {
                // No system can read a folder as a file.
                std::fs::create_dir(blob).unwrap();
            }
        }
        std::fs::remove_file(&vault.header_path).unwrap();
        std::fs::write(&vault.vault_db_path, b"a damaged database").unwrap();

        let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

        let _kept = KeptCopies::of(&vault);
        assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
        let synced = files([("synced.txt", "synced.txt")]);
        assert_eq!(open_all_files(&vault).await, synced);
        vault.sync_with(&vault.cloud).await.expect("sync");
        assert_eq!(
            open_all_files(&vault.fetch_on_second_device().await).await,
            synced
        );
    }
}

/// A read error can be over in a moment, for example on a network drive. The file is nowhere else, so the
/// fetch may not go on without it at once.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_that_puts_a_copy_aside_tries_a_blob_again_that_can_not_be_read() {
    let _lock = ceremony_lock().await;
    let mut vault = create_damaged_vault_with_a_waiting_file_on_the_list().await;
    let blob = waiting_blob(&vault);
    let contents = std::fs::read(&blob).unwrap();
    std::fs::remove_file(&blob).unwrap();
    // No system can read a folder as a file.
    std::fs::create_dir(&blob).unwrap();
    let vault_id = vault.vault_id.to_uuid().to_string();
    let fetching = vault.directory.with_file_name("fetching").join(vault_id);
    let drive_comes_back = tokio::spawn(async move {
        while !fetching.join("staging").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        std::fs::remove_dir(&blob).unwrap();
        std::fs::write(&blob, contents).unwrap();
    });

    let copy = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    drive_comes_back.abort();
    let _kept = KeptCopies::of(&vault);
    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&vault).await, waiting);
}

/// The user has moved the vault's folder to a bigger drive, and linked it. The drive can also be unplugged, and
/// on Linux its folder is still there then, but empty.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_keeps_a_linked_folder() {
    enum Drive {
        PluggedIn,
        Gone,
        Empty,
    }
    let _lock = ceremony_lock().await;
    for drive in [Drive::PluggedIn, Drive::Gone, Drive::Empty] {
        let mut vault = create_vault_with_waiting_file(Tier::One).await;
        std::fs::remove_file(&vault.header_path).unwrap();
        std::fs::write(&vault.vault_db_path, b"a damaged database").unwrap();
        let bigger_drive = tempfile::tempdir().unwrap();
        let target = bigger_drive.path().join("vault");
        std::fs::rename(&vault.directory, &target).unwrap();
        link_folder(&vault.directory, &target);
        let unplugged = bigger_drive.path().join("unplugged");
        if !matches!(drive, Drive::PluggedIn) {
            std::fs::rename(&target, &unplugged).unwrap();
        }
        if matches!(drive, Drive::Empty) {
            std::fs::create_dir(&target).unwrap();
        }

        let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

        if matches!(drive, Drive::Empty) {
            std::fs::remove_dir(&target).unwrap();
        }
        if !matches!(drive, Drive::PluggedIn) {
            std::fs::rename(&unplugged, &target).unwrap();
        }
        let kept = KeptCopies::of(&vault);
        assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
        assert_eq!(
            std::fs::read(kept.0[0].join("vault.db")).unwrap(),
            b"a damaged database"
        );
    }
}

/// The app was stopped after it had put the old copy aside, and before the new vault was in its place. The
/// user must still hear about it, and get the waiting files that are on the list.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_after_a_stop_halfway_still_uses_the_kept_copy() {
    let _lock = ceremony_lock().await;
    let mut vault = create_damaged_vault_with_a_waiting_file_on_the_list().await;
    let vault_id = vault.vault_id.to_uuid();
    std::fs::create_dir_all(replaced_vaults_folder(&vault)).unwrap();
    let kept = replaced_vaults_folder(&vault).join(format!("{vault_id}-1"));
    std::fs::rename(&vault.directory, &kept).unwrap();

    let copy = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
    assert_eq!(KeptCopies::of(&vault).0, [kept]);
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&vault).await, waiting);
}

/// A database that is in use for a moment isn't one with other keys.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_while_another_program_uses_the_database_changes_nothing() {
    const NOTHING: u32 = 0;
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_with_waiting_file(Tier::One).await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let before = contents_of_folder(&vault.directory);
    let other_program = hold_open(&vault.vault_db_path, NOTHING);

    let result = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

    drop(other_program);
    assert!(
        matches!(result, Err(AuthenticationError::VaultFilesInUse)),
        "{result:?}"
    );
    assert_eq!(contents_of_folder(&vault.directory), before);
    assert!(KeptCopies::of(&vault).0.is_empty());
    let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;
    assert_eq!(copy.expect("the next try"), CopyOnThisComputer::Used);
    assert_eq!(open_all_files(&vault).await, both_files());
}

/// A header that is in use for a moment isn't missing. Without it, a good copy would seem to have other keys.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_while_another_program_uses_a_header_changes_nothing() {
    const NOTHING: u32 = 0;
    let _lock = ceremony_lock().await;
    for is_waiting_header in [false, true] {
        let mut vault = create_vault_with_waiting_file(Tier::One).await;
        let mut header_path = vault.header_path.clone();
        if is_waiting_header {
            header_path.set_file_name("vault-header-next.json");
            std::fs::rename(&vault.header_path, &header_path).unwrap();
        }
        change_password_elsewhere(&vault).await;
        let before = contents_of_folder(&vault.directory);
        let other_program = hold_open(&header_path, NOTHING);

        let result = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

        drop(other_program);
        assert!(
            matches!(result, Err(AuthenticationError::VaultFilesInUse)),
            "{result:?}"
        );
        assert_eq!(contents_of_folder(&vault.directory), before);
        assert!(KeptCopies::of(&vault).0.is_empty());
    }
}

/// The newer list replaces the database. If it can't, it may not be written over it either: a copy that
/// stops halfway would leave neither.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_never_writes_into_the_database_that_it_replaces() {
    const READ_AND_WRITE: u32 = 3;
    let _lock = ceremony_lock().await;
    let mut first = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&first, TEST_PASSWORD).await.unwrap();
    first.sync_with(&first.cloud).await.expect("sync");
    let second = first.fetch_on_second_device().await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    add_file(&first, root_of(&first).await, "waiting.txt").await;
    first.session.lock().await;
    std::fs::remove_file(&first.header_path).unwrap();
    let other_program = hold_open(&first.vault_db_path, READ_AND_WRITE);

    let result = fetch(&mut first, Login::Phrase(&phrase, None)).await;

    drop(other_program);
    assert!(
        matches!(result, Err(AuthenticationError::VaultFilesInUse)),
        "{result:?}"
    );
    let copy = fetch(&mut first, Login::Phrase(&phrase, None)).await;
    assert_eq!(copy.expect("the next try"), CopyOnThisComputer::Used);
    let expected = files([("second.txt", "second.txt"), ("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&first).await, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_keeps_the_waiting_file() {
    let _lock = ceremony_lock().await;
    for tier in [Tier::One, Tier::Two] {
        let mut vault = create_vault_on_disk(tier).await;
        let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
        vault.sync_with(&vault.cloud).await.expect("sync");
        let root = root_of(&vault).await;
        add_file(&vault, root, "waiting.txt").await;
        vault.session.lock().await;
        std::fs::remove_file(&vault.header_path).unwrap();
        let new_key_file = (tier == Tier::Two).then(|| vault.key_drive.join("new.key"));

        let copy = fetch(&mut vault, Login::Phrase(&phrase, new_key_file.clone())).await;

        assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Used);
        let waiting = files([("waiting.txt", "waiting.txt")]);
        assert_eq!(open_all_files(&vault).await, waiting);
        vault.sync_with(&vault.cloud).await.expect("sync");
        vault.session.lock().await;
        vault
            .unlock(TEST_NEW_PASSWORD, new_key_file)
            .await
            .expect("the vault must open with the new password");
    }
}

/// The recovery makes new keys, and with those this device can't read the list of the other one any more.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_takes_over_the_files_of_another_device() {
    let _lock = ceremony_lock().await;
    let mut first = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&first, TEST_PASSWORD).await.unwrap();
    first.sync_with(&first.cloud).await.expect("sync");
    let second = first.fetch_on_second_device().await;
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    add_file(&first, root_of(&first).await, "waiting.txt").await;
    first.session.lock().await;
    std::fs::remove_file(&first.header_path).unwrap();

    let copy = fetch(&mut first, Login::Phrase(&phrase, None)).await;

    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Used);
    let expected = files([("second.txt", "second.txt"), ("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&first).await, expected);
    first.sync_with(&first.cloud).await.expect("sync");
}

/// Without knowing whether the cloud has newer files, new keys could lock them out.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_that_loses_the_connection_changes_nothing() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.expect("sync");
    vault.session.lock().await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let database = std::fs::read(&vault.vault_db_path).unwrap();
    vault
        .cloud
        .inject_failure(MANIFEST_BACKUP_BLOB_NAME, CloudTransportErrorKind::Timeout)
        .await;

    let result = fetch(&mut vault, Login::Phrase(&phrase, None)).await;

    assert!(
        matches!(result, Err(AuthenticationError::StorageUnreachable)),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&vault.vault_db_path).unwrap(), database);
    assert!(!vault.header_path.exists());
    let copy = fetch(&mut vault, Login::Phrase(&phrase, None)).await;
    assert_eq!(copy.expect("the next try"), CopyOnThisComputer::Used);
}

/// The USB drive for the new key file is gone. The old copy may only move when everything has worked.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_without_a_place_for_the_key_file_changes_nothing() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::Two).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.expect("sync");
    vault.session.lock().await;
    std::fs::remove_file(&vault.header_path).unwrap();
    std::fs::write(&vault.vault_db_path, b"a damaged database").unwrap();
    let before = contents_of_folder(&vault.directory);
    let missing_drive = vault.key_drive.join("missing").join("arx-runa.key");

    let result = fetch(&mut vault, Login::Phrase(&phrase, Some(missing_drive))).await;

    assert!(result.is_err(), "{result:?}");
    assert_eq!(contents_of_folder(&vault.directory), before);
    assert!(KeptCopies::of(&vault).0.is_empty());
}

/// The same, while the database that is there fits. The user plugs the drive in and tries again.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_works_after_a_try_without_a_place_for_the_key_file() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::Two).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.expect("sync");
    let root = root_of(&vault).await;
    add_file(&vault, root, "waiting.txt").await;
    vault.session.lock().await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let drive = vault.key_drive.join("drive");
    let key_file = drive.join("arx-runa.key");

    let result = fetch(&mut vault, Login::Phrase(&phrase, Some(key_file.clone()))).await;

    assert!(result.is_err(), "{result:?}");
    assert!(!vault.header_path.exists());
    std::fs::create_dir(&drive).unwrap();
    let copy = fetch(&mut vault, Login::Phrase(&phrase, Some(key_file))).await;
    assert_eq!(copy.expect("the next try"), CopyOnThisComputer::Used);
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&vault).await, waiting);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_of_a_vault_that_can_be_opened_here_is_refused() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.expect("sync");
    vault.session.lock().await;
    let before = contents_of_folder(&vault.directory);

    for login in [Login::Password(TEST_PASSWORD), Login::Phrase(&phrase, None)] {
        let result = fetch(&mut vault, login).await;

        assert!(
            matches!(result, Err(AuthenticationError::VaultAlreadyOnThisComputer)),
            "{result:?}"
        );
        assert_eq!(contents_of_folder(&vault.directory), before);
    }
}

/// The list of vaults shows it and it opens, so its files may not be put aside.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_of_a_vault_with_a_slightly_damaged_header_is_refused() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_with_waiting_file(Tier::One).await;
    let mut header = vault.saved_header();
    header.key_file_blake3 = Some("not a fingerprint".to_owned());
    std::fs::write(&vault.header_path, serde_json::to_vec(&header).unwrap()).unwrap();
    change_password_elsewhere(&vault).await;
    let before = contents_of_folder(&vault.directory);

    let result = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    assert!(
        matches!(result, Err(AuthenticationError::VaultAlreadyOnThisComputer)),
        "{result:?}"
    );
    assert_eq!(contents_of_folder(&vault.directory), before);
}

/// The password was changed here, and the app stopped before the new header was in its place. Then the old
/// one got lost. The cloud has the old keys, so only the new header on this computer fits.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_uses_the_header_of_an_interrupted_password_change() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    let root = root_of(&vault).await;
    add_file(&vault, root, "waiting.txt").await;
    let old_header = vault.saved_header();
    let full_cloud = super::scenarios_key_change::FullCloud;
    let changed = change_test_password(&vault, &full_cloud, None).await;
    assert!(matches!(changed, Ok(false)), "{changed:?}");
    vault.session.lock().await;
    let new_header = undo_the_last_step(&vault, &old_header).await;
    std::fs::remove_file(&vault.header_path).unwrap();
    // Another leftover that can't be read does no harm. No system can read a folder as a file.
    let unreadable = super::scenarios_key_change::leftover_path().await;
    std::fs::create_dir(&unreadable).unwrap();

    let copy = fetch(&mut vault, Login::Password(TEST_NEW_PASSWORD)).await;

    std::fs::remove_dir(unreadable).unwrap();
    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Used);
    assert_eq!(vault.saved_header(), new_header);
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&vault).await, waiting);
    vault
        .sync_with(&vault.cloud)
        .await
        .expect("the next sync must send the new keys");
}

/// The password was changed on two devices, and here that was interrupted. The cloud has the keys and files
/// of the other device, so a recovery here may not claim that it has replaced them.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_with_the_phrase_does_not_replace_keys_that_another_device_made() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.expect("sync");
    let second = vault.fetch_on_second_device().await;
    let old_header = vault.saved_header();
    let full_cloud = super::scenarios_key_change::FullCloud;
    let changed = change_test_password(&vault, &full_cloud, Some(phrase.as_bytes())).await;
    assert!(matches!(changed, Ok(false)), "{changed:?}");
    let root = root_of(&vault).await;
    add_file(&vault, root, "waiting.txt").await;
    vault.session.lock().await;
    undo_the_last_step(&vault, &old_header).await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let changed = change_test_password(&second, &second.cloud, Some(phrase.as_bytes())).await;
    assert!(matches!(changed, Ok(true)), "{changed:?}");
    add_file(&second, root_of(&second).await, "second.txt").await;
    second.sync_with(&second.cloud).await.expect("sync");
    let in_cloud = contents_of(&vault.cloud).await;

    let copy = fetch(&mut vault, Login::Phrase(&phrase, None)).await;

    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Used);
    let waiting = files([("waiting.txt", "waiting.txt")]);
    assert_eq!(open_all_files(&vault).await, waiting);
    let result = vault.sync_with(&vault.cloud).await;
    assert!(
        matches!(result, Err(SyncError::KeysChangedElsewhere)),
        "{result:?}"
    );
    assert_unchanged(&vault.cloud, &in_cloud).await;
}

/// The vault is only on this computer in name: its header is there, but not its database.
#[tokio::test(flavor = "multi_thread")]
async fn test_recover_with_phrase_without_a_database_does_not_blame_the_phrase() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.session.lock().await;
    std::fs::remove_file(&vault.vault_db_path).unwrap();
    let request = RecoverWithPhraseRequest {
        phrase: phrase.as_bytes(),
        vault_db_path: vault.vault_db_path.clone(),
        new_password_bytes: TEST_NEW_PASSWORD,
        new_key_file_path: None,
        argon2_params: test_parameters(),
        argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
        vault_location: VaultLocation::ThisComputer(vault.saved_header()),
    };

    let result = recover_with_phrase(request, &test_session_manager(), &vault.cloud).await;

    assert!(
        matches!(result, Err(AuthenticationError::VaultHeaderInvalid)),
        "{result:?}"
    );
}

/// The database is gone, for example because a virus scanner took it away. It can come back, and only then
/// the waiting files can be read, so they may not be deleted.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_without_a_database_keeps_the_files_that_wait_in_the_folder() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_with_waiting_file(Tier::One).await;
    std::fs::remove_file(&vault.vault_db_path).unwrap();
    // SQLite would play this back into the new database.
    let journal = vault.directory.join("vault.db-journal");
    std::fs::write(&journal, b"left by an app that was killed").unwrap();
    let before = contents_of_folder(&vault.directory);

    let copy = fetch(&mut vault, Login::Password(TEST_PASSWORD)).await;

    let kept = KeptCopies::of(&vault);
    assert_eq!(copy.expect("fetch"), CopyOnThisComputer::Kept);
    assert_eq!(contents_of_folder(&kept.0[0]), before);
    assert!(!journal.exists());
    let synced = files([("synced.txt", "synced.txt")]);
    assert_eq!(open_all_files(&vault).await, synced);
}

/// The header can also disappear while the vault is open.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetch_while_a_vault_is_open_changes_nothing() {
    let _lock = ceremony_lock().await;
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.expect("sync");
    add_file(&vault, root_of(&vault).await, "waiting.txt").await;
    std::fs::remove_file(&vault.header_path).unwrap();
    let before = contents_of_folder(&vault.directory);
    let request = RecoverVaultRequest {
        password_bytes: TEST_PASSWORD,
        key_source: None,
        vault_db_path: vault.vault_db_path.clone(),
        vault_header: None,
    };

    let result = recover_vault(request, &vault.session, &vault.cloud).await;

    assert!(
        matches!(result, Err(AuthenticationError::SessionAlreadyActive)),
        "{result:?}"
    );
    assert_eq!(contents_of_folder(&vault.directory), before);
}

/// The user wants the vault gone, so no copy with its files may stay behind.
#[tokio::test(flavor = "multi_thread")]
async fn test_delete_vault_also_deletes_its_replaced_copies_and_a_stopped_fetch() {
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::One).await;
    let folder = replaced_vaults_folder(&vault);
    let vault_id = vault.vault_id.to_uuid();
    let copies = [1, 2].map(|number| folder.join(format!("{vault_id}-{number}")));
    let of_another_vault = folder.join(format!("{}-1", uuid::Uuid::new_v4()));
    let fetching = vault.directory.with_file_name("fetching");
    let stopped_fetch = fetching.join(vault_id.to_string());
    for copy in copies.iter().chain([&of_another_vault, &stopped_fetch]) {
        std::fs::create_dir_all(copy.join("staging")).unwrap();
        std::fs::write(copy.join("vault.db"), b"database").unwrap();
    }
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(std::mem::replace(
        &mut vault.session,
        test_session_manager(),
    ));
    let app = tauri::test::mock_app();
    app.manage(state);

    let result = delete_vault("DELETE".to_owned(), app.state()).await;

    result.expect("the vault must be deleted");
    assert!(copies.iter().all(|copy| !copy.exists()));
    assert!(!stopped_fetch.exists());
    assert!(of_another_vault.join("vault.db").exists());
    std::fs::remove_dir_all(of_another_vault).unwrap();
}

/// If a copy can't be deleted, the user must hear it while the vault is still there to try again.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn test_delete_vault_with_a_replaced_copy_in_use_deletes_nothing_else() {
    const READ: u32 = 1;
    let _lock = ceremony_lock().await;
    let mut vault = create_vault_on_disk(Tier::One).await;
    let vault_id = vault.vault_id.to_uuid();
    let copy = replaced_vaults_folder(&vault).join(format!("{vault_id}-1"));
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(copy.join("vault.db"), b"database").unwrap();
    let mut state = AppState::construct_default();
    state.session_manager = Arc::new(std::mem::replace(
        &mut vault.session,
        test_session_manager(),
    ));
    let app = tauri::test::mock_app();
    app.manage(state);
    let other_program = hold_open(&copy.join("vault.db"), READ);

    let result = delete_vault("DELETE".to_owned(), app.state()).await;

    drop(other_program);
    assert!(result.is_err());
    assert!(vault.vault_db_path.exists());
    let next_try = delete_vault("DELETE".to_owned(), app.state()).await;
    next_try.expect("the vault must still be open");
    assert!(!copy.exists());
    assert!(!vault.directory.exists());
}
