//! Files that another program may have open, such as a virus scanner or a backup program.

use std::path::Path;
use std::time::Duration;

/// How long to wait before each new try to rename something that another program has open.
const RETRY_DELAYS_MILLISECONDS: [u64; 6] = [50, 100, 200, 400, 800, 1_600];

/// Renames a file or folder, and waits a few seconds if another program has it open.
///
/// # Errors
/// Nothing was renamed, and a file at `to` is still the old one.
pub(crate) async fn rename_when_closed(from: &Path, to: &Path) -> std::io::Result<()> {
    for delay in RETRY_DELAYS_MILLISECONDS {
        match tokio::fs::rename(from, to).await {
            Err(error) if is_open_in_another_program(&error) => {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            result => return result,
        }
    }
    tokio::fs::rename(from, to).await
}

/// Returns whether a rename failed because another program has one of the files open.
fn is_open_in_another_program(error: &std::io::Error) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    is_in_use(error) || (cfg!(windows) && error.raw_os_error() == Some(ERROR_ACCESS_DENIED))
}

/// Returns whether a file can't be read or written because another program uses it. Only Windows refuses that.
pub(crate) fn is_in_use(error: &std::io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        )
}
