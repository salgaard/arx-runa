//! A folder that is used as storage: on this computer, on a drive or on a network share.

use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// A full path in the notation of this system, for the messages.
const EXAMPLE: &str = if cfg!(windows) {
    r"E:\arx-runa"
} else if cfg!(target_os = "macos") {
    "/Volumes/USB/arx-runa"
} else {
    "/media/usb/arx-runa"
};

/// Why a folder can't be used as storage. The texts are shown to the user.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StorageFolderError {
    #[error("Choose a folder for the storage.")]
    Missing,
    #[error("Type the full path of the folder, for example {EXAMPLE}.")]
    NotAFullPath,
    #[error("The path of the folder can't have '..' or invisible characters in it.")]
    UnsafePath,
    #[error(
        "Windows doesn't allow this folder name. It can't have < > : \" | ? * in it, or end with a \
         space or a dot."
    )]
    NameNotAllowed,
    #[error("Choose a folder, not a whole drive or network share. For example {EXAMPLE}.")]
    WholeDrive,
    #[error("Choose a folder inside your home folder, not the home folder itself.")]
    HomeFolder,
    #[error(
        "OneDrive syncs this folder. Choose OneDrive as the storage instead, or a folder that \
         OneDrive doesn't sync."
    )]
    SyncedByOneDrive,
}

/// A folder that rclone can use as storage.
///
/// [`Self::parse`] is the only way to make one, and the only check of such a path in the app. It
/// says nothing about whether the folder exists: a drive can be disconnected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StorageFolder(PathBuf);

impl StorageFolder {
    /// Checks a path that the user has typed, or that is saved in a vault.
    ///
    /// It must be a full path. rclone would look for any other one in the folder that the app was
    /// started from, and that can be another folder each time. A path that was saved on another
    /// system isn't a full path here either.
    pub(crate) fn parse(path: &str) -> Result<Self, StorageFolderError> {
        if path.trim().is_empty() {
            return Err(StorageFolderError::Missing);
        }
        let folder = Path::new(path);
        if !is_full_path(folder) {
            return Err(StorageFolderError::NotAFullPath);
        }
        let has_parent = folder.components().any(|part| part == Component::ParentDir);
        if has_parent || path.chars().any(char::is_control) {
            return Err(StorageFolderError::UnsafePath);
        }
        if cfg!(windows) && folder.components().any(has_a_name_that_windows_changes) {
            return Err(StorageFolderError::NameNotAllowed);
        }
        Ok(Self(folder.to_path_buf()))
    }

    /// Refuses a place that has other files too: a whole drive, the user's home folder, or a folder
    /// that OneDrive syncs. For a new vault or backup, because this would mix its files with those.
    pub(crate) fn refuse_shared_place(
        &self,
        home_folder: Option<&Path>,
    ) -> Result<(), StorageFolderError> {
        let has_a_name = |part: Component<'_>| matches!(part, Component::Normal(_));
        if !self.0.components().any(has_a_name) {
            return Err(StorageFolderError::WholeDrive);
        }

        let folder = comparable_parts(&self.0);
        let home_folder = home_folder.map(comparable_parts);
        let Some(inside_home) = home_folder.and_then(|home| folder.strip_prefix(&home[..])) else {
            return Ok(());
        };
        let first_inside_onedrive = match inside_home {
            [] => return Err(StorageFolderError::HomeFolder),
            [first, ..] if cfg!(windows) => Some(first),
            [library, cloud_storage, first, ..]
                if cfg!(target_os = "macos")
                    && library == "library"
                    && cloud_storage == "cloudstorage" =>
            {
                Some(first)
            }
            _ => None,
        };
        // "OneDrive", but also "OneDrive - Company" and "OneDrive-Personal".
        if first_inside_onedrive.is_some_and(|name| name.starts_with("onedrive")) {
            return Err(StorageFolderError::SyncedByOneDrive);
        }
        Ok(())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// Returns the path as rclone wants it behind the name of a remote.
    pub(crate) fn for_rclone(&self) -> String {
        let path = self.0.to_string_lossy();
        // On other systems, a backslash is a normal character in a name.
        if cfg!(windows) {
            path.replace('\\', "/")
        } else {
            path.into_owned()
        }
    }
}

#[cfg(not(windows))]
fn is_full_path(path: &Path) -> bool {
    path.is_absolute()
}

/// Accepts `E:\folder` and `\\server\share\folder`. Windows has more kinds of paths, such as
/// `\\.\device` and `\\?\E:\folder`, but rclone doesn't know them all.
#[cfg(windows)]
fn is_full_path(path: &Path) -> bool {
    use std::path::Prefix;

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    path.is_absolute() && matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(..))
}

/// Finds names that Windows and rclone understand differently, so that the app would check one folder
/// and rclone would write in another. Windows drops a space or dot at the end, and a colon leads to a
/// hidden part of a file. rclone puts another character in the place of each.
fn has_a_name_that_windows_changes(part: Component<'_>) -> bool {
    let Component::Normal(name) = part else {
        return false;
    };
    let name = name.to_string_lossy();
    name.ends_with([' ', '.']) || name.contains(['<', '>', ':', '"', '|', '?', '*'])
}

/// Splits a path so that two paths to the same folder give the same parts. Windows and macOS don't
/// tell capital and small letters apart.
fn comparable_parts(path: &Path) -> Vec<String> {
    path.components()
        .map(|part| {
            let part = part.as_os_str().to_string_lossy();
            if cfg!(any(windows, target_os = "macos")) {
                part.to_lowercase()
            } else {
                part.into_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{StorageFolder, StorageFolderError};
    use std::path::Path;

    fn error_for(path: &str) -> Option<StorageFolderError> {
        StorageFolder::parse(path).err()
    }

    #[test]
    fn test_storage_folder_must_be_a_full_path() {
        assert_eq!(error_for(""), Some(StorageFolderError::Missing));
        assert_eq!(error_for("  "), Some(StorageFolderError::Missing));
        for path in ["backup", "./backup", "../backup", "~/backup", "a/b"] {
            assert_eq!(
                error_for(path),
                Some(StorageFolderError::NotAFullPath),
                "{path}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn test_storage_folder_on_windows() {
        for (path, for_rclone) in [
            (r"E:\arx-runa", "E:/arx-runa"),
            ("E:/arx-runa", "E:/arx-runa"),
            // A vault that is already there must stay reachable.
            (r"E:\", "E:/"),
            (r"\\server\share\my vault", "//server/share/my vault"),
            ("//server/share/vault", "//server/share/vault"),
            (r"E:\version 1..2", "E:/version 1..2"),
        ] {
            assert_eq!(
                StorageFolder::parse(path).map(|folder| folder.for_rclone()),
                Ok(for_rclone.to_owned()),
                "{path}"
            );
        }
        for path in [
            "E:",
            "E:backup",
            r"\backup",
            "/home/user/vault",
            r"\\server",
            r"\\?\E:\vault",
            r"\\.\PhysicalDrive0",
        ] {
            assert_eq!(
                error_for(path),
                Some(StorageFolderError::NotAFullPath),
                "{path}"
            );
        }
        for path in [
            r"E:\vault ",
            r"E:\vault.\files",
            r"E:\vault:stream",
            "E:\\\"vault\"",
            r"\\server\share\what?",
        ] {
            assert_eq!(
                error_for(path),
                Some(StorageFolderError::NameNotAllowed),
                "{path}"
            );
        }
        for path in [r"E:\vault\..\other", "E:\\vault\0", "E:\\vault\nother"] {
            assert_eq!(
                error_for(path),
                Some(StorageFolderError::UnsafePath),
                "{path}"
            );
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn test_storage_folder_on_unix() {
        for path in [
            "/media/usb/arx-runa",
            "/",
            "/home/user/a:b",
            r"/home/user/a\b",
            "/home/user/what? ",
            "/home/user/version 1..2",
        ] {
            assert_eq!(
                StorageFolder::parse(path).map(|folder| folder.for_rclone()),
                Ok(path.to_owned())
            );
        }
        assert_eq!(
            error_for(r"E:\vault"),
            Some(StorageFolderError::NotAFullPath)
        );
        for path in ["/home/user/../other", "/vault\0", "/vault\nother"] {
            assert_eq!(
                error_for(path),
                Some(StorageFolderError::UnsafePath),
                "{path}"
            );
        }
    }

    #[test]
    fn test_new_storage_folder_can_not_be_a_place_with_other_files() {
        let (root, home) = if cfg!(windows) {
            (r"C:\", r"C:\Users\user")
        } else {
            ("/", "/home/user")
        };
        let check = |path: &str| {
            StorageFolder::parse(path)
                .unwrap()
                .refuse_shared_place(Some(Path::new(home)))
        };

        assert_eq!(check(root), Err(StorageFolderError::WholeDrive));
        assert_eq!(check(home), Err(StorageFolderError::HomeFolder));
        assert_eq!(
            check(&format!("{home}/")),
            Err(StorageFolderError::HomeFolder)
        );
        assert_eq!(check(&format!("{home}/arx-runa")), Ok(()));
        assert_eq!(check(&format!("{home}2")), Ok(()));
    }

    #[cfg(windows)]
    #[test]
    fn test_new_storage_folder_can_not_be_a_whole_share_or_in_onedrive() {
        let check = |path: &str| {
            StorageFolder::parse(path)
                .unwrap()
                .refuse_shared_place(Some(Path::new(r"C:\Users\user")))
        };
        assert_eq!(
            check(r"\\server\share"),
            Err(StorageFolderError::WholeDrive)
        );
        assert_eq!(check(r"\\server\share\vault"), Ok(()));
        assert_eq!(check(r"c:\users\USER"), Err(StorageFolderError::HomeFolder));
        for path in [
            r"C:\Users\user\OneDrive",
            r"c:\users\user\onedrive\vault",
            r"C:\Users\user\OneDrive - Company\vault",
        ] {
            assert_eq!(
                check(path),
                Err(StorageFolderError::SyncedByOneDrive),
                "{path}"
            );
        }
        assert_eq!(check(r"D:\OneDrive\vault"), Ok(()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_new_storage_folder_can_not_be_in_onedrive() {
        let check = |path: &str| {
            StorageFolder::parse(path)
                .unwrap()
                .refuse_shared_place(Some(Path::new("/Users/user")))
        };
        assert_eq!(
            check("/Users/user/Library/CloudStorage/OneDrive-Personal/vault"),
            Err(StorageFolderError::SyncedByOneDrive)
        );
        assert_eq!(check("/Users/user/OneDrive/vault"), Ok(()));
    }
}
