//! Deletes what this computer has of a vault outside its own folder.

use std::io::ErrorKind;
use std::path::Path;

use super::ceremonies::fetching_directory;
use super::replaced_vaults::delete_copies_of;

/// Deletes the copies of a vault that were replaced, and what a fetch that was stopped has left.
///
/// Call it while the vault is still there, so that the user can try again after an error.
///
/// # Errors
/// The first problem. The rest is deleted anyway.
pub(crate) async fn delete_other_copies(
    vault_directory: &Path,
    vault_id: &str,
) -> std::io::Result<()> {
    let fetching = fetching_directory(vault_directory, vault_id);
    let stopped_fetch = match tokio::fs::remove_dir_all(fetching).await {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    let copies = delete_copies_of(vault_directory, vault_id).await;
    stopped_fetch.and(copies)
}
