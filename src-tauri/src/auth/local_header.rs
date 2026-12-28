//! The vault header on this computer, and how to change it safely.
//!
//! The header holds the salt that turns the password into keys, so it must always fit the key of
//! the vault's database. They are two files, and two files can't change in one step. New keys are
//! therefore put in place like this:
//!
//! 1. [`save_next_header`] writes the new header next to the old one.
//! 2. The database gets its new key.
//! 3. [`use_next_header`] puts the new header in the old one's place.
//!
//! Wherever this stops, one of the two headers fits the database. [`find_other_headers`] finds the
//! ones to try when the normal one doesn't.

use std::path::{Path, PathBuf};

use super::error::AuthenticationError;
use super::staging;
use crate::platform::files_in_use::rename_when_closed;
use crate::storage::cloud::vault_header::VaultHeader;

/// Name of the header in the vault's folder.
const HEADER_FILE_NAME: &str = "vault-header.json";

/// Name of a new header that waits for the database to get its new key.
const NEXT_HEADER_FILE_NAME: &str = "vault-header-next.json";

/// Name of the file that versions 0.1.7 to 0.1.10 left in the config folder when an upload failed.
///
/// If the password was being changed, it is the only copy of the header that fits the database.
const LEFTOVER_HEADER_FILE_NAME: &str = "pending-vault-header.json";

/// A saved header that may fit the database when the normal one doesn't.
#[derive(Debug)]
pub(crate) struct OtherHeader {
    /// The header itself.
    pub(crate) header: VaultHeader,
    path: PathBuf,
}

/// Returns where the header of the vault with this database is saved.
pub(crate) fn header_path_for(vault_db_path: &Path) -> Result<PathBuf, AuthenticationError> {
    vault_db_path
        .parent()
        .map(|directory| directory.join(HEADER_FILE_NAME))
        .ok_or(AuthenticationError::VaultHeaderInvalid)
}

/// Saves the header for the new keys next to the normal one. Call it before the database changes.
///
/// It replaces an earlier one, so first make sure that the normal header fits the database.
pub(crate) async fn save_next_header(
    header_path: &Path,
    header: &VaultHeader,
) -> Result<(), AuthenticationError> {
    let json =
        serde_json::to_vec_pretty(header).map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    let next_path = header_path.with_file_name(NEXT_HEADER_FILE_NAME);
    staging::write_owner_only(&next_path, &json).await?;
    sync_directory_of(next_path).await
}

/// Puts the next header in the normal one's place. Call it when the database has its new key.
pub(crate) async fn use_next_header(header_path: &Path) -> std::io::Result<()> {
    rename_when_closed(
        &header_path.with_file_name(NEXT_HEADER_FILE_NAME),
        header_path,
    )
    .await
}

/// Reads the normal header, for changing the keys or sending it to the cloud.
///
/// # Errors
/// - [`AuthenticationError::KeyChangeUnfinished`] — a header with other keys is waiting, so the
///   normal one may not fit the database. The next unlock finds out which one does.
/// - [`AuthenticationError::VaultHeaderInvalid`] — the header is missing or damaged.
/// - [`AuthenticationError::VaultFilesInUse`] — one of the two can't be read now.
pub(crate) async fn read_current_header(
    header_path: &Path,
) -> Result<VaultHeader, AuthenticationError> {
    let header = read_header(header_path)
        .await?
        .ok_or(AuthenticationError::VaultHeaderInvalid)?;
    let waiting = read_header(&header_path.with_file_name(NEXT_HEADER_FILE_NAME)).await?;
    if waiting.is_some_and(|waiting| has_other_keys(&waiting, &header)) {
        return Err(AuthenticationError::KeyChangeUnfinished);
    }
    Ok(header)
}

/// Returns whether the vault has a normal header, so that the app shows it. The values in it can still be
/// wrong.
pub(super) async fn has_header(
    header_path: &Path,
    vault_id: &str,
) -> Result<bool, AuthenticationError> {
    let header = read_header(header_path).await?;
    Ok(header.is_some_and(|header| header.vault_id == vault_id))
}

/// Returns whether `other` belongs to the same vault as `current`, but gives other keys.
fn has_other_keys(other: &VaultHeader, current: &VaultHeader) -> bool {
    other.vault_id == current.vault_id && other.argon2_salt != current.argon2_salt
}

/// Replaces the header in one step, so a power cut can't leave half a file.
pub(crate) async fn replace_header(
    header_path: &Path,
    header: &VaultHeader,
) -> Result<(), AuthenticationError> {
    save_next_header(header_path, header).await?;
    use_next_header(header_path).await.map_err(|error| {
        tracing::error!(?error, "Failed to replace the saved vault header");
        AuthenticationError::VaultHeaderInvalid
    })
}

/// What [`find_other_headers`] has found.
pub(crate) struct OtherHeaders {
    pub(crate) found: Vec<OtherHeader>,
    /// Why one of them can't be read now. That may be the one that fits, so this is the answer if none of the
    /// others does.
    pub(crate) unreadable: Option<AuthenticationError>,
}

/// Finds the headers that an interrupted key change left behind for the same vault.
///
/// Headers with the same salt as `current` are left out, because they give the same keys.
pub(crate) async fn find_other_headers(header_path: &Path, current: &VaultHeader) -> OtherHeaders {
    let mut others = OtherHeaders {
        found: Vec::new(),
        unreadable: None,
    };
    for path in other_header_paths(header_path) {
        let mut header = match read_header(&path).await {
            Ok(Some(header)) if has_other_keys(&header, current) => header,
            Ok(_) => continue,
            Err(error) => {
                others.unreadable = Some(error);
                continue;
            }
        };
        // A file that was meant for the cloud doesn't have the name.
        if header.name.is_none() {
            header.name.clone_from(&current.name);
        }
        others.found.push(OtherHeader { header, path });
    }
    others
}

/// Makes a header from [`find_other_headers`] the normal one, after it opened the database.
pub(crate) async fn adopt_header(
    header_path: &Path,
    other: &OtherHeader,
) -> Result<(), AuthenticationError> {
    // Written to its own file, the next header would be the only copy while it is written.
    if other.path == header_path.with_file_name(NEXT_HEADER_FILE_NAME) {
        return use_next_header(header_path).await.map_err(|error| {
            tracing::error!(?error, "Failed to put the next vault header in place");
            AuthenticationError::VaultHeaderInvalid
        });
    }
    replace_header(header_path, &other.header).await?;
    remove_header(&other.path).await;
    Ok(())
}

/// Removes this vault's other headers. Call it only when the normal one has opened the database.
pub(crate) async fn remove_other_headers(header_path: &Path, vault_id: &str) {
    for path in other_header_paths(header_path) {
        if read_header(&path)
            .await
            .is_ok_and(|header| header.is_some_and(|header| header.vault_id == vault_id))
        {
            remove_header(&path).await;
        }
    }
}

/// Returns where other headers can be, with the most likely one first.
fn other_header_paths(header_path: &Path) -> Vec<PathBuf> {
    let mut paths = vec![header_path.with_file_name(NEXT_HEADER_FILE_NAME)];
    if let Some(directory) = crate::platform::application_directories::config_directory() {
        paths.push(directory.join(LEFTOVER_HEADER_FILE_NAME));
    }
    paths
}

/// Reads a header, or returns `None` if there is none at `path` or it is damaged.
///
/// # Errors
/// If it can't be read now, for example because another program has it open.
async fn read_header(path: &Path) -> Result<Option<VaultHeader>, AuthenticationError> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            tracing::error!(?error, "Failed to read a saved vault header");
            return Err(AuthenticationError::VaultFilesInUse);
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(header) => Ok(Some(header)),
        Err(error) => {
            tracing::warn!(?error, "Ignoring a saved vault header that is damaged");
            Ok(None)
        }
    }
}

/// Removes a header that is no longer needed. Leaving it behind does no harm.
async fn remove_header(path: &Path) {
    if let Err(error) = staging::remove_if_exists(path).await {
        tracing::warn!(?error, "Failed to remove an unused vault header");
    }
}

/// Makes sure that a new file is still in its folder after a power cut.
///
/// Windows has no such step: its file system logs the new name itself.
async fn sync_directory_of(path: PathBuf) -> Result<(), AuthenticationError> {
    #[cfg(unix)]
    {
        let directory = path
            .parent()
            .map(Path::to_path_buf)
            .ok_or(AuthenticationError::VaultHeaderInvalid)?;
        tokio::fs::File::open(&directory)
            .await
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?
            .sync_all()
            .await
            .map_err(|_| AuthenticationError::VaultHeaderInvalid)?;
    }
    #[cfg(not(unix))]
    drop(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::cloud::vault_header::Argon2ParametersJson;

    fn header_with_salt(vault_id: &str, salt: &str) -> VaultHeader {
        VaultHeader {
            vault_id: vault_id.to_owned(),
            schema_version: VaultHeader::SCHEMA_VERSION,
            tier: 1,
            argon2_salt: salt.to_owned(),
            argon2_params: Argon2ParametersJson {
                memory_cost: 65_536,
                time_cost: 3,
                parallelism: 4,
            },
            key_file_blake3: None,
            recovery_slots: Vec::new(),
            name: Some("Vault".to_owned()),
        }
    }

    #[tokio::test]
    async fn test_read_current_header_while_another_header_waits_returns_key_change_unfinished() {
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let current = header_with_salt("unfinished", "old");
        replace_header(&header_path, &current).await.unwrap();
        save_next_header(&header_path, &header_with_salt("unfinished", "new"))
            .await
            .unwrap();

        let result = read_current_header(&header_path).await;

        assert!(
            matches!(result, Err(AuthenticationError::KeyChangeUnfinished)),
            "got: {result:?}"
        );
    }

    #[tokio::test]
    async fn test_read_current_header_with_the_same_keys_waiting_returns_the_normal_header() {
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let current = header_with_salt("same", "old");
        replace_header(&header_path, &current).await.unwrap();
        save_next_header(&header_path, &current).await.unwrap();

        assert_eq!(read_current_header(&header_path).await.unwrap(), current);
    }

    #[tokio::test]
    async fn test_read_current_header_without_a_header_returns_vault_header_invalid() {
        let directory = tempfile::tempdir().unwrap();

        let result = read_current_header(&directory.path().join(HEADER_FILE_NAME)).await;

        assert!(matches!(
            result,
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }

    /// Without the header that fits, a good database seems to have other keys. A folder can't be read as a
    /// file on any system.
    #[tokio::test]
    async fn test_header_that_can_not_be_read_now_is_not_a_missing_one() {
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let current = header_with_salt("busy", "old");
        assert!(!has_header(&header_path, "busy").await.unwrap());
        replace_header(&header_path, &current).await.unwrap();
        assert!(has_header(&header_path, "busy").await.unwrap());
        assert!(!has_header(&header_path, "another vault").await.unwrap());
        std::fs::create_dir(directory.path().join(NEXT_HEADER_FILE_NAME)).unwrap();

        let others = find_other_headers(&header_path, &current).await;
        let normal = read_current_header(&header_path).await;

        assert!(others.found.is_empty());
        for error in [others.unreadable, normal.err()] {
            assert!(
                matches!(error, Some(AuthenticationError::VaultFilesInUse)),
                "{error:?}"
            );
        }
        std::fs::remove_file(&header_path).unwrap();
        std::fs::create_dir(&header_path).unwrap();
        assert!(has_header(&header_path, "busy").await.is_err());
    }

    /// Antivirus programs open new files for a moment. Only Windows refuses to rename them then.
    #[cfg(windows)]
    #[tokio::test]
    async fn test_use_next_header_while_another_program_reads_it_waits_and_succeeds() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let next = header_with_salt("busy", "new");
        save_next_header(&header_path, &next).await.unwrap();
        let other_program = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(directory.path().join(NEXT_HEADER_FILE_NAME))
            .unwrap();
        let closing = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(other_program);
        });

        let result = use_next_header(&header_path).await;

        closing.await.unwrap();
        assert!(result.is_ok(), "got: {result:?}");
        assert_eq!(read_header(&header_path).await.unwrap(), Some(next));
    }

    #[tokio::test]
    async fn test_find_other_headers_after_an_interrupted_change_returns_the_next_header() {
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let current = header_with_salt("find-next", "old");
        let next = header_with_salt("find-next", "new");
        save_next_header(&header_path, &next).await.unwrap();

        let found = find_other_headers(&header_path, &current).await.found;

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].header, next);
    }

    #[tokio::test]
    async fn test_find_other_headers_skips_another_vault_the_same_salt_and_damaged_files() {
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let current = header_with_salt("skip", "old");

        for useless in [
            header_with_salt("another vault", "new"),
            header_with_salt("skip", "old"),
        ] {
            save_next_header(&header_path, &useless).await.unwrap();
            assert!(
                find_other_headers(&header_path, &current)
                    .await
                    .found
                    .is_empty()
            );
        }
        std::fs::write(directory.path().join(NEXT_HEADER_FILE_NAME), b"{ half").unwrap();
        assert!(
            find_other_headers(&header_path, &current)
                .await
                .found
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_adopt_header_replaces_the_normal_header_and_leaves_no_other() {
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let current = header_with_salt("adopt", "old");
        let next = header_with_salt("adopt", "new");
        replace_header(&header_path, &current).await.unwrap();
        save_next_header(&header_path, &next).await.unwrap();

        let found = find_other_headers(&header_path, &current).await.found;
        adopt_header(&header_path, &found[0]).await.unwrap();

        assert_eq!(read_header(&header_path).await.unwrap(), Some(next));
        assert!(!directory.path().join(NEXT_HEADER_FILE_NAME).exists());
    }

    #[tokio::test]
    async fn test_remove_other_headers_keeps_the_header_of_another_vault() {
        let directory = tempfile::tempdir().unwrap();
        let header_path = directory.path().join(HEADER_FILE_NAME);
        let next_path = directory.path().join(NEXT_HEADER_FILE_NAME);
        save_next_header(&header_path, &header_with_salt("mine", "new"))
            .await
            .unwrap();

        remove_other_headers(&header_path, "another vault").await;
        assert!(next_path.exists());
        remove_other_headers(&header_path, "mine").await;
        assert!(!next_path.exists());
    }

    #[test]
    fn test_header_path_for_a_path_without_folder_returns_vault_header_invalid() {
        assert!(matches!(
            header_path_for(Path::new("")),
            Err(AuthenticationError::VaultHeaderInvalid)
        ));
    }
}
