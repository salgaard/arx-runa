//! Asks a drive to confirm that a file is really written.

use std::fs::File;
use std::io::{Error, ErrorKind, Result};

/// Waits until a file is really on its drive, and not only in the computer's memory.
///
/// Some drives, mostly network drives, can't confirm that. The file is written there all the same, so that is
/// no error. Every other error is one, such as a full drive.
pub(crate) fn confirm_written(file: &File) -> Result<()> {
    match ask_drive(file) {
        Err(error) if is_unsupported(&error) => Ok(()),
        answer => answer,
    }
}

#[cfg(not(target_os = "macos"))]
fn ask_drive(file: &File) -> Result<()> {
    file.sync_all()
}

/// On macOS, `sync_all` also asks the drive to empty its own cache. Many drives can't do that, and don't agree on
/// how to say so. So `fsync` decides whenever that fails: all of them know it, and it reports a full drive.
#[cfg(target_os = "macos")]
fn ask_drive(file: &File) -> Result<()> {
    use std::os::fd::AsRawFd as _;

    if file.sync_all().is_ok() {
        return Ok(());
    }
    loop {
        // SAFETY: `file` is borrowed, so its descriptor stays open during the call.
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Returns whether the drive can't confirm it, which says nothing about the file.
fn is_unsupported(error: &Error) -> bool {
    // Answers that Rust doesn't count as `Unsupported`.
    // "Incorrect function" and "The request is not supported".
    #[cfg(windows)]
    const OTHER_ANSWERS: &[i32] = &[1, 50];
    // "Inappropriate ioctl for device", from a driver for exFAT.
    #[cfg(target_os = "macos")]
    const OTHER_ANSWERS: &[i32] = &[libc::ENOTTY];
    // "Invalid argument": the manual of `fsync` gives it this meaning.
    #[cfg(not(any(windows, target_os = "macos")))]
    const OTHER_ANSWERS: &[i32] = &[libc::EINVAL];

    error.kind() == ErrorKind::Unsupported
        || error
            .raw_os_error()
            .is_some_and(|code| OTHER_ANSWERS.contains(&code))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that a normal file is confirmed.
    #[test]
    fn test_confirm_written_accepts_a_normal_file() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(1000).unwrap();
        confirm_written(&file).unwrap();
    }

    /// Verifies that something that can't confirm the writing is accepted. These devices really can't.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn test_confirm_written_accepts_a_device_that_cannot_confirm() {
        let path = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let device = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        device.sync_all().unwrap_err();
        confirm_written(&device).unwrap();
    }

    /// Verifies that only the answers of a drive that can't confirm the writing are accepted, and no real error.
    #[test]
    fn test_is_unsupported_tells_a_drive_that_cannot_confirm_from_a_real_error() {
        // The real errors: access is denied, the disk is damaged, it is full, and it is gone.
        #[cfg(windows)]
        let (unsupported, real_errors) = ([1, 50], [5, 23, 112, 59]);
        #[cfg(target_os = "macos")]
        let (unsupported, real_errors) = (
            [libc::ENOTSUP, libc::ENOTTY],
            [libc::EACCES, libc::EIO, libc::ENOSPC, libc::ENXIO],
        );
        #[cfg(not(any(windows, target_os = "macos")))]
        let (unsupported, real_errors) = (
            [libc::EOPNOTSUPP, libc::EINVAL],
            [libc::EACCES, libc::EIO, libc::ENOSPC, libc::ENXIO],
        );

        for code in unsupported {
            assert!(is_unsupported(&Error::from_raw_os_error(code)), "{code}");
        }
        for code in real_errors {
            assert!(!is_unsupported(&Error::from_raw_os_error(code)), "{code}");
        }
    }
}
