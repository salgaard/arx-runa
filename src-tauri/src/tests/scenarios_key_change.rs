//! Scenario tests: a password or key file change that is interrupted (Use Case 3).
//!
//! The vault header and the database are separate files. Whatever goes wrong while the keys
//! change, the files on disk must still open with the old or the new password.

use async_trait::async_trait;
use std::collections::HashMap;

use crate::auth::UnlockMethods;
use crate::auth::ceremonies::test_support::*;
use crate::auth::local_header::{replace_header, save_next_header};
use crate::auth::{
    Argon2MigrationIntent, AuthenticationError, ChangePasswordRequest, FileKeySource,
    RecoverWithPhraseRequest, RotateKeyFileRequest, SessionManager, SetupRecoveryRequest, Tier,
    VaultLocation, change_password, recover_with_phrase, rotate_key_file, setup_recovery,
};
use crate::storage::cloud::mock::{CloudTransportErrorKind, MockCloudTransport, OLD_LISTS};
use crate::storage::cloud::vault_header::VaultHeader;
use crate::storage::cloud::{
    CloudTransport, CloudTransportError, MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME,
};
use crate::storage::pipeline::LARGEST_BLOB_BYTES;

/// A storage that can be read, but where every upload fails because it is full.
#[derive(Debug)]
pub(super) struct FullCloud(MockCloudTransport);

impl FullCloud {
    /// Has what `cloud` has.
    pub(super) fn of(cloud: &MockCloudTransport) -> Self {
        Self(cloud.clone())
    }
}

#[async_trait]
impl CloudTransport for FullCloud {
    async fn upload_blob(
        &self,
        _local_path: &std::path::Path,
        _remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        Err(CloudTransportError::Other("the storage is full".to_owned()))
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &std::path::Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        self.0
            .download_blob(remote_path, local_path, largest_size)
            .await
    }

    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.0.delete_for_good(remote_path).await
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        self.0.move_to_trash(remote_path).await
    }

    async fn look_up(
        &self,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        self.0.look_up(remote_paths).await
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        self.0.list_blobs(remote_prefix).await
    }
}

/// Changes the vault's password from [`TEST_PASSWORD`] to [`TEST_NEW_PASSWORD`].
pub(super) async fn change_test_password(
    vault: &VaultOnDisk,
    cloud: &dyn CloudTransport,
    recovery_phrase: Option<&[u8]>,
) -> Result<bool, AuthenticationError> {
    let request = ChangePasswordRequest {
        current_password_bytes: TEST_PASSWORD,
        new_password_bytes: TEST_NEW_PASSWORD,
        current_key_source: None,
        recovery_phrase,
        argon2_params: test_parameters(),
        argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
    };
    change_password(
        request,
        &vault.session.vault().unwrap(),
        cloud,
        &mut vault.saved_header(),
        &vault.vault_id,
    )
    .await
}

/// Changes the vault's key file to the returned one.
pub(super) async fn rotate_test_key_file(
    vault: &VaultOnDisk,
    cloud: &dyn CloudTransport,
) -> (std::path::PathBuf, Result<bool, AuthenticationError>) {
    let old_key_source = FileKeySource::new(vault.key_file_path.clone().expect("tier 2"));
    let new_key_file_path = vault.key_drive.join("second.key");
    let request = RotateKeyFileRequest {
        password_bytes: TEST_PASSWORD,
        current_key_source: &old_key_source,
        target_new_key_file_path: new_key_file_path.clone(),
        recovery_phrase: None,
        argon2_params: test_parameters(),
        argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
    };
    let result = rotate_key_file(
        request,
        &vault.session.vault().unwrap(),
        cloud,
        &mut vault.saved_header(),
        &vault.vault_id,
    )
    .await;
    (new_key_file_path, result)
}

/// Returns the vault header that is in the cloud.
pub(super) async fn vault_header_in(cloud: &dyn CloudTransport) -> VaultHeader {
    let directory = temp_dir();
    let path = directory.path().join("header.json");
    cloud
        .download_blob("vault-header.json", &path, LARGEST_BLOB_BYTES)
        .await
        .expect("the cloud must have a header");
    serde_json::from_slice(&std::fs::read(path).expect("the header must be readable"))
        .expect("the header must be valid")
}

/// Gives the vault a recovery phrase.
pub(super) async fn set_up_test_recovery(
    vault: &VaultOnDisk,
    current_password: &[u8],
) -> Result<zeroize::Zeroizing<String>, AuthenticationError> {
    let key_source = vault.key_file_path.clone().map(FileKeySource::new);
    setup_recovery(
        SetupRecoveryRequest {
            current_password_bytes: current_password,
            current_key_source: key_source.as_ref().map(|source| source as _),
            argon2_params: test_parameters(),
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
        },
        &vault.session.vault().unwrap(),
        &vault.cloud,
        &mut vault.saved_header(),
        &vault.vault_id,
    )
    .await
}

/// Puts the saved headers back to how they are if the app stops when the database has its new
/// key, but the new header isn't in place yet. Returns the new header.
pub(super) async fn undo_the_last_step(
    vault: &VaultOnDisk,
    old_header: &VaultHeader,
) -> VaultHeader {
    let new_header = vault.saved_header();
    replace_header(&vault.header_path, old_header)
        .await
        .expect("the old header must be saved");
    save_next_header(&vault.header_path, &new_header)
        .await
        .expect("the new header must be saved");
    new_header
}

/// Where versions 0.1.7 to 0.1.10 left the new header when its upload failed.
pub(super) async fn leftover_path() -> std::path::PathBuf {
    crate::auth::staging::staging_directory()
        .await
        .expect("the config folder must exist")
        .join("pending-vault-header.json")
}

/// Leaves the files as versions 0.1.7 to 0.1.10 did when the upload of the new header failed.
async fn leave_files_like_older_versions(vault: &VaultOnDisk, old_header: &VaultHeader) {
    let mut cloud_header = vault.saved_header();
    cloud_header.name = None;
    cloud_header.key_file_blake3 = None;
    let json = serde_json::to_vec_pretty(&cloud_header).expect("the header must serialise");
    std::fs::write(leftover_path().await, json).expect("the leftover must be saved");
    replace_header(&vault.header_path, old_header)
        .await
        .expect("the old header must be saved");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_change_password_with_failed_upload_vault_opens_with_new_password() {
    let vault = create_vault_on_disk(Tier::One).await;

    let result = change_test_password(&vault, &FullCloud::of(&vault.cloud), None).await;
    vault.session.lock().await;

    vault
        .unlock(TEST_NEW_PASSWORD, None)
        .await
        .expect("the vault must open with the new password");
    assert!(
        matches!(result, Ok(false)),
        "the password was changed, but not in the cloud, got: {result:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_change_password_with_working_upload_reports_that_the_cloud_is_updated() {
    let vault = create_vault_on_disk(Tier::One).await;

    let result = change_test_password(&vault, &vault.cloud, None).await;

    assert!(matches!(result, Ok(true)), "got: {result:?}");
    assert_eq!(cloud_needs_new_keys(&vault.session).await, Some(false));
}

/// Known issue 6: Settings said that a deleted recovery phrase still worked, and the other way round.
#[tokio::test(flavor = "multi_thread")]
async fn test_open_vault_knows_what_opens_it_after_each_key_change() {
    for (tier, key_file) in [(Tier::One, false), (Tier::Two, true)] {
        let vault = create_vault_on_disk(tier).await;
        let expect_phrase = async |recovery_phrase: bool, when: &str| {
            let expected = UnlockMethods {
                key_file,
                recovery_phrase,
            };
            let methods = vault.session.unlock_methods().await;
            assert_eq!(methods, Some(expected), "{when}");
        };
        expect_phrase(false, "a new vault").await;

        set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
        expect_phrase(true, "after setting up a phrase").await;

        if key_file {
            rotate_test_key_file(&vault, &vault.cloud).await.1.unwrap();
        } else {
            change_test_password(&vault, &vault.cloud, None)
                .await
                .unwrap();
        }
        expect_phrase(false, "after a key change without the phrase").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_open_vault_still_has_the_phrase_after_a_password_change_with_it() {
    let vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();

    change_test_password(&vault, &vault.cloud, Some(phrase.as_bytes()))
        .await
        .unwrap();

    let methods = vault.session.unlock_methods().await.unwrap();
    assert!(methods.recovery_phrase);
}

/// The phrase is only shown if it was saved, so Settings may not say that there is one either.
#[tokio::test(flavor = "multi_thread")]
async fn test_open_vault_has_no_phrase_after_a_setup_that_failed() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault
        .cloud
        .inject_failure(
            VAULT_HEADER_BLOB_NAME,
            CloudTransportErrorKind::Other("the storage is full".to_owned()),
        )
        .await;

    let result = set_up_test_recovery(&vault, TEST_PASSWORD).await;

    assert!(result.is_err());
    let methods = vault.session.unlock_methods().await.unwrap();
    assert!(!methods.recovery_phrase);
}

/// The normal header is then the one from before the change, but another one opens the vault.
#[tokio::test(flavor = "multi_thread")]
async fn test_unlock_after_an_interrupted_change_knows_the_header_that_opened_the_vault() {
    let vault = create_vault_on_disk(Tier::One).await;
    set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    let old_header = vault.saved_header();
    change_test_password(&vault, &vault.cloud, None)
        .await
        .unwrap();
    vault.session.lock().await;
    assert_eq!(vault.session.unlock_methods().await, None);
    undo_the_last_step(&vault, &old_header).await;

    let session = vault.unlock(TEST_NEW_PASSWORD, None).await.unwrap();

    let methods = session.unlock_methods().await.unwrap();
    assert!(!methods.recovery_phrase, "the change removed the phrase");
}

/// A vault that is fetched or recovered is opened in other ways than with the password form.
#[tokio::test(flavor = "multi_thread")]
async fn test_fetched_and_recovered_vaults_know_what_opens_them() {
    let vault = create_vault_on_disk(Tier::Two).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.unwrap();
    let expected = Some(UnlockMethods {
        key_file: true,
        recovery_phrase: true,
    });

    let fetched = vault.fetch_on_second_device().await;
    assert_eq!(fetched.session.unlock_methods().await, expected);

    vault.session.lock().await;
    recover_with_phrase(
        RecoverWithPhraseRequest {
            phrase: phrase.as_bytes(),
            vault_db_path: vault.vault_db_path.clone(),
            new_password_bytes: TEST_NEW_PASSWORD,
            new_key_file_path: Some(vault.key_drive.join("second.key")),
            argon2_params: test_parameters(),
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
            vault_location: VaultLocation::ThisComputer(vault.saved_header()),
        },
        &vault.session,
        &vault.cloud,
    )
    .await
    .unwrap();
    assert_eq!(vault.session.unlock_methods().await, expected);
}

/// A password change that starts after a lock would put its new keys into the memory of a vault that is locked by then.
#[tokio::test(flavor = "multi_thread")]
async fn test_change_password_is_refused_once_the_vault_is_locking() {
    let vault = create_vault_on_disk(Tier::One).await;
    let handle = vault.session.vault().unwrap();
    vault.session.lock().await;

    let request = ChangePasswordRequest {
        current_password_bytes: TEST_PASSWORD,
        new_password_bytes: TEST_NEW_PASSWORD,
        current_key_source: None,
        recovery_phrase: None,
        argon2_params: test_parameters(),
        argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
    };
    let mut header = vault.saved_header();
    let result =
        change_password(request, &handle, &vault.cloud, &mut header, &vault.vault_id).await;

    assert!(
        matches!(result, Err(AuthenticationError::SessionNotActive)),
        "got: {result:?}"
    );
    vault
        .unlock(TEST_PASSWORD, None)
        .await
        .expect("the vault must still open with the old password");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_rotate_key_file_with_failed_upload_vault_opens_with_new_key_file() {
    let vault = create_vault_on_disk(Tier::Two).await;

    let (new_key_file_path, result) =
        rotate_test_key_file(&vault, &FullCloud::of(&vault.cloud)).await;
    vault.session.lock().await;

    vault
        .unlock(TEST_PASSWORD, Some(new_key_file_path))
        .await
        .expect("the vault must open with the new key file");
    assert!(
        matches!(result, Ok(false)),
        "the key file was changed, but not in the cloud, got: {result:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_unlock_after_a_stop_before_the_database_change_opens_with_old_password() {
    let vault = create_vault_on_disk(Tier::One).await;
    let old_header = vault.saved_header();
    vault.session.lock().await;
    let mut unused_header = old_header.clone();
    unused_header.argon2_salt = "bmV2ZXIgdXNlZCBmb3IgdGhlIGRhdGFiYXNlICAgICA=".to_owned();
    save_next_header(&vault.header_path, &unused_header)
        .await
        .expect("the new header must be saved");

    vault
        .unlock(TEST_PASSWORD, None)
        .await
        .expect("the vault must open with the old password");

    assert_eq!(vault.saved_header(), old_header);
    assert!(!vault.directory.join("vault-header-next.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn test_unlock_after_a_stop_before_the_new_header_is_in_place_opens_with_new_password() {
    let vault = create_vault_on_disk(Tier::One).await;
    let old_header = vault.saved_header();
    change_test_password(&vault, &vault.cloud, None)
        .await
        .expect("the password must change");
    vault.session.lock().await;
    let new_header = undo_the_last_step(&vault, &old_header).await;

    let session = vault
        .unlock(TEST_NEW_PASSWORD, None)
        .await
        .expect("the vault must open with the new password");

    assert_eq!(vault.saved_header(), new_header);
    assert!(!vault.directory.join("vault-header-next.json").exists());
    assert_eq!(cloud_needs_new_keys(&session).await, Some(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_unlock_with_wrong_password_after_a_stop_keeps_both_headers() {
    let vault = create_vault_on_disk(Tier::One).await;
    let old_header = vault.saved_header();
    change_test_password(&vault, &vault.cloud, None)
        .await
        .expect("the password must change");
    vault.session.lock().await;
    undo_the_last_step(&vault, &old_header).await;

    let result = vault.unlock(TEST_WRONG_PASSWORD, None).await;

    assert!(matches!(
        result.err(),
        Some(AuthenticationError::InvalidCredentials)
    ));
    assert_eq!(vault.saved_header(), old_header);
    assert!(vault.directory.join("vault-header-next.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn test_recover_with_phrase_after_a_stop_before_the_new_header_is_in_place_succeeds() {
    let vault = create_vault_on_disk(Tier::One).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    let old_header = vault.saved_header();
    change_test_password(&vault, &vault.cloud, Some(phrase.as_bytes()))
        .await
        .expect("the password must change");
    vault.session.lock().await;
    undo_the_last_step(&vault, &old_header).await;

    let session = test_session_manager();
    recover_with_phrase(
        RecoverWithPhraseRequest {
            phrase: phrase.as_bytes(),
            vault_db_path: vault.vault_db_path.clone(),
            new_password_bytes: b"a third password for the vault",
            new_key_file_path: None,
            argon2_params: test_parameters(),
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
            vault_location: VaultLocation::ThisComputer(vault.saved_header()),
        },
        &session,
        &vault.cloud,
    )
    .await
    .expect("the recovery phrase must open the vault");
    session.lock().await;

    vault
        .unlock(b"a third password for the vault", None)
        .await
        .expect("the vault must open with the password from the recovery");
}

/// Recovers a vault that is on the computer, with a new key file at `new_key_file_path`.
pub(super) async fn recover_test_vault(
    vault: &VaultOnDisk,
    phrase: &str,
    new_key_file_path: std::path::PathBuf,
) -> Result<(), AuthenticationError> {
    let session = test_session_manager();
    recover_test_vault_with(vault, phrase, new_key_file_path, &session, &vault.cloud).await
}

/// Like [`recover_test_vault`], with this session and cloud.
pub(super) async fn recover_test_vault_with(
    vault: &VaultOnDisk,
    phrase: &str,
    new_key_file_path: std::path::PathBuf,
    session: &SessionManager,
    cloud: &dyn CloudTransport,
) -> Result<(), AuthenticationError> {
    let vault_location = if vault.vault_db_path.exists() {
        VaultLocation::ThisComputer(vault.saved_header())
    } else {
        VaultLocation::Storage(None)
    };
    recover_with_phrase(
        RecoverWithPhraseRequest {
            phrase: phrase.as_bytes(),
            vault_db_path: vault.vault_db_path.clone(),
            new_password_bytes: TEST_NEW_PASSWORD,
            new_key_file_path: Some(new_key_file_path),
            argon2_params: test_parameters(),
            argon2_migration_intent: Argon2MigrationIntent::PreserveTrusted,
            vault_location,
        },
        session,
        cloud,
    )
    .await
    .map(|_| ())
}

#[tokio::test(flavor = "multi_thread")]
async fn test_recover_with_phrase_when_the_key_file_already_exists_changes_nothing() {
    let vault = create_vault_on_disk(Tier::Two).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    vault.session.lock().await;
    let existing_key_file = vault.key_drive.join("arx-runa.key");
    std::fs::write(&existing_key_file, b"the key file of another vault").unwrap();

    let result = recover_test_vault(&vault, &phrase, existing_key_file.clone()).await;

    assert!(
        vault.vault_db_path.exists(),
        "the database was there before the recovery, so it must be kept"
    );
    assert!(
        matches!(result, Err(AuthenticationError::KeyFileAlreadyExists)),
        "got: {result:?}"
    );
    assert_eq!(
        std::fs::read(&existing_key_file).unwrap(),
        b"the key file of another vault"
    );
    vault
        .unlock(TEST_PASSWORD, vault.key_file_path.clone())
        .await
        .expect("the vault must open with the old password and key file");
}

/// The key file can also fail for other reasons, such as a USB drive that was removed.
#[tokio::test(flavor = "multi_thread")]
async fn test_recover_with_phrase_when_the_key_file_cannot_be_written_keeps_the_vault() {
    let vault = create_vault_on_disk(Tier::Two).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");
    vault.session.lock().await;
    let missing_folder = vault.key_drive.join("removed-drive");

    let result = recover_test_vault(&vault, &phrase, missing_folder.join("arx-runa.key")).await;

    assert!(result.is_err(), "the key file can't be written");
    assert!(
        vault.vault_db_path.exists(),
        "the database was there before the recovery, so it must be kept"
    );
    vault
        .unlock(TEST_PASSWORD, vault.key_file_path.clone())
        .await
        .expect("the vault must open with the old password and key file");
}

/// The waiting header is the only one that fits the database, so nothing may replace it.
#[tokio::test(flavor = "multi_thread")]
async fn test_change_password_with_a_header_that_does_not_fit_keeps_the_waiting_header() {
    let vault = create_vault_on_disk(Tier::One).await;
    let old_header = vault.saved_header();
    change_test_password(&vault, &vault.cloud, None)
        .await
        .expect("the password must change");
    undo_the_last_step(&vault, &old_header).await;

    // The header in the cloud would stop the change earlier, so use storage without one.
    let deletion = vault.cloud.delete_for_good(VAULT_HEADER_BLOB_NAME).await;
    deletion.expect("the header must be deleted");
    let result = change_test_password(&vault, &FullCloud::of(&vault.cloud), None).await;
    vault.session.lock().await;

    assert!(matches!(
        result,
        Err(AuthenticationError::InvalidCredentials)
    ));
    vault
        .unlock(TEST_NEW_PASSWORD, None)
        .await
        .expect("the waiting header must still open the vault");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_unlock_opens_a_vault_that_an_older_version_locked() {
    let vault = create_vault_on_disk(Tier::Two).await;
    let old_header = vault.saved_header();
    let (new_key_file_path, result) = rotate_test_key_file(&vault, &vault.cloud).await;
    result.expect("the key file must change");
    vault.session.lock().await;
    let new_header = vault.saved_header();
    leave_files_like_older_versions(&vault, &old_header).await;

    vault
        .unlock(TEST_PASSWORD, Some(new_key_file_path))
        .await
        .expect("the vault must open with the new key file");

    assert_eq!(
        vault.saved_header(),
        new_header,
        "the name and the key file's fingerprint must be back"
    );
    assert!(!leftover_path().await.exists());
}

/// One leftover file that can't be read may not keep the user out, if another header fits. If none does, it
/// may be the one, so the password isn't wrong for sure.
#[tokio::test(flavor = "multi_thread")]
async fn test_unlock_with_an_unreadable_leftover_uses_the_header_that_fits() {
    let vault = create_vault_on_disk(Tier::One).await;
    let old_header = vault.saved_header();
    change_test_password(&vault, &vault.cloud, None)
        .await
        .expect("the password must be changed");
    vault.session.lock().await;
    undo_the_last_step(&vault, &old_header).await;
    // No system can read a folder as a file.
    let leftover = leftover_path().await;
    std::fs::create_dir(&leftover).unwrap();

    let wrong = vault.unlock(b"another-password-2026", None).await;
    let right = vault.unlock(TEST_NEW_PASSWORD, None).await;

    std::fs::remove_dir(leftover).unwrap();
    assert!(
        matches!(wrong, Err(AuthenticationError::VaultFilesInUse)),
        "it can't be told that the password is wrong"
    );
    right.expect("the vault must open with the header that fits");
}

/// The old password still opens the old header and the old list, wherever they are left.
#[tokio::test(flavor = "multi_thread")]
async fn test_nothing_that_the_old_password_opens_is_left_after_a_password_change() {
    let vault = create_vault_on_disk(Tier::One).await;
    for _ in 0..2 {
        vault.sync_with(&vault.cloud).await.unwrap();
        assert!(vault.cloud.old_versions().await.is_empty());
    }

    let is_in_cloud = change_test_password(&vault, &vault.cloud, None).await;

    assert!(is_in_cloud.expect("the password must be changed"));
    assert!(vault.cloud.old_versions().await.is_empty());
    assert!(vault.cloud.trash().await.is_empty());
    assert_eq!(
        vault.cloud.list_blobs("").await.unwrap(),
        [MANIFEST_BACKUP_BLOB_NAME, VAULT_HEADER_BLOB_NAME]
    );
}

/// The new password counts from the moment that the cloud has it, so this is not an error.
#[tokio::test(flavor = "multi_thread")]
async fn test_old_lists_that_cannot_be_removed_go_with_the_next_sync() {
    let vault = create_vault_on_disk(Tier::One).await;
    vault.sync_with(&vault.cloud).await.unwrap();
    vault
        .cloud
        .inject_failure(OLD_LISTS, CloudTransportErrorKind::Timeout)
        .await;

    let is_in_cloud = change_test_password(&vault, &vault.cloud, None).await;

    assert!(is_in_cloud.expect("the password must be changed"));
    assert!(!vault.cloud.old_versions().await.is_empty());
    vault.sync_with(&vault.cloud).await.unwrap();
    assert!(vault.cloud.old_versions().await.is_empty());
}

/// Someone recovers a vault because another person knows the password.
#[tokio::test(flavor = "multi_thread")]
async fn test_nothing_that_the_old_password_opens_is_left_after_a_recovery() {
    let vault = create_vault_on_disk(Tier::Two).await;
    let phrase = set_up_test_recovery(&vault, TEST_PASSWORD).await.unwrap();
    vault.sync_with(&vault.cloud).await.unwrap();
    vault.session.lock().await;

    recover_test_vault(&vault, &phrase, vault.key_drive.join("new.key"))
        .await
        .expect("the phrase must open the vault");

    assert_eq!(
        vault_header_in(&vault.cloud).await.argon2_salt,
        vault.saved_header().argon2_salt,
        "the cloud must have the new keys"
    );
    assert!(vault.cloud.old_versions().await.is_empty());
    assert!(vault.cloud.trash().await.is_empty());
}

/// The cloud still has the old keys then, so a new header alone would not fit the rest.
#[tokio::test(flavor = "multi_thread")]
async fn test_setup_recovery_after_a_failed_upload_asks_for_a_sync_and_changes_nothing() {
    let vault = create_vault_on_disk(Tier::One).await;
    let header_in_cloud = vault_header_in(&vault.cloud).await;
    change_test_password(&vault, &FullCloud::of(&vault.cloud), None)
        .await
        .expect("the change must count although the upload fails");

    let result = set_up_test_recovery(&vault, TEST_NEW_PASSWORD).await;

    assert!(
        matches!(result, Err(AuthenticationError::SyncNeeded)),
        "the phrase would not open the copy in the cloud"
    );
    assert_eq!(vault_header_in(&vault.cloud).await, header_in_cloud);
    assert!(vault.saved_header().recovery_slots.is_empty());
}

/// A phrase that isn't saved would never work, so the user must not get it.
#[tokio::test(flavor = "multi_thread")]
async fn test_setup_recovery_when_the_header_cannot_be_saved_returns_no_phrase() {
    let vault = create_vault_on_disk(Tier::One).await;
    std::fs::create_dir(vault.directory.join("vault-header-next.json"))
        .expect("a folder must block the file");

    let result = set_up_test_recovery(&vault, TEST_PASSWORD).await;

    assert!(result.is_err(), "the phrase isn't saved");
    assert!(vault.saved_header().recovery_slots.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn test_setup_recovery_saves_the_phrase_in_the_header_on_the_computer() {
    let vault = create_vault_on_disk(Tier::One).await;

    set_up_test_recovery(&vault, TEST_PASSWORD)
        .await
        .expect("the recovery phrase must be set up");

    assert_eq!(vault.saved_header().recovery_slots.len(), 1);
}
