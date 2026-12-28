//! Copies of vaults that were replaced when the vault was fetched from its storage.
//!
//! Such a copy doesn't open with the keys in the storage, or its database is damaged or gone. Nobody can tell
//! whether it has files that are nowhere else, so its folder is moved out of the way. Only deleting the vault removes
//! it. The app can't open it: that needs the header that belongs to it, for example from an old backup.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::platform::files_in_use::rename_when_closed;

/// Name of the folder. The window tells it to the user.
const DIRECTORY_NAME: &str = "replaced-vaults";

/// Returns the folder for replaced copies. It is next to the vault's folder and so on the same drive, because
/// a folder can't be renamed to another one. The app only looks for vaults one level higher.
fn directory(vault_directory: &Path) -> PathBuf {
    vault_directory.with_file_name(DIRECTORY_NAME)
}

/// Moves the folder of a vault to the replaced ones. Returns `false` if there is none, or nothing in it.
///
/// # Errors
/// The folder is still where it was.
pub(super) async fn keep(vault_directory: &Path, vault_id: &str) -> std::io::Result<bool> {
    let metadata = match tokio::fs::symlink_metadata(vault_directory).await {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        metadata => metadata?,
    };
    // A link is always kept. The drive that it leads to can be unplugged now, and then it seems empty.
    if !metadata.is_symlink() {
        let mut entries = tokio::fs::read_dir(vault_directory).await?;
        if entries.next_entry().await?.is_none() {
            tokio::fs::remove_dir(vault_directory).await?;
            return Ok(false);
        }
    }
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let directory = directory(vault_directory);
    tokio::fs::create_dir_all(&directory).await?;
    let kept = directory.join(format!("{vault_id}-{seconds}"));
    rename_when_closed(vault_directory, &kept).await?;
    Ok(true)
}

/// Returns whether there is a replaced copy of a vault.
pub(super) async fn has_copies_of(vault_directory: &Path, vault_id: &str) -> std::io::Result<bool> {
    Ok(!copies_of(vault_directory, vault_id).await?.is_empty())
}

/// Deletes all replaced copies of a vault, because the user deletes the vault.
///
/// # Errors
/// The first problem. The other copies are deleted anyway.
pub(super) async fn delete_copies_of(
    vault_directory: &Path,
    vault_id: &str,
) -> std::io::Result<()> {
    let mut result = Ok(());
    for copy in copies_of(vault_directory, vault_id).await? {
        result = result.and(tokio::fs::remove_dir_all(copy).await);
    }
    result
}

/// Returns the folders of the replaced copies of a vault.
pub(super) async fn copies_of(
    vault_directory: &Path,
    vault_id: &str,
) -> std::io::Result<Vec<PathBuf>> {
    let mut entries = match tokio::fs::read_dir(directory(vault_directory)).await {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let prefix = format!("{vault_id}-");
    let mut copies = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            copies.push(entry.path());
        }
    }
    Ok(copies)
}
