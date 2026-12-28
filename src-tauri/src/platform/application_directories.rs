//! Where the app keeps its own files.
//!
//! The real folders hold the developer's own vaults, so tests must stay out of them. Unit
//! tests get a folder in the system's temporary directory, and debug builds use the folder in
//! `ARX_RUNA_DATA_DIR` when it is set, as the e2e tests do. Release builds ignore the variable.

use std::ffi::OsString;
use std::path::PathBuf;

/// Name of the app's folder inside the platform's folders.
const APPLICATION_DIRECTORY_NAME: &str = "arx-runa";

/// Environment variable that moves all of the app's files in a debug build.
const DIRECTORY_OVERRIDE_VARIABLE: &str = "ARX_RUNA_DATA_DIR";

/// Returns the folder for vaults, logs and staged files.
///
/// `None` if the platform has no data folder.
pub(crate) fn data_directory() -> Option<PathBuf> {
    application_directory(dirs::data_dir())
}

/// Returns the folder with the vaults. Each one has a folder in it that is named after its ID.
///
/// `None` if the platform has no data folder.
pub(crate) fn vaults_directory() -> Option<PathBuf> {
    data_directory().map(|directory| directory.join("vaults"))
}

/// Returns the folder for settings and pending vault headers.
///
/// `None` if the platform has no config folder.
pub(crate) fn config_directory() -> Option<PathBuf> {
    application_directory(dirs::config_dir())
}

/// Returns the folder for files that belong to this computer only.
///
/// `None` if the platform has no local data folder.
pub(crate) fn local_data_directory() -> Option<PathBuf> {
    application_directory(dirs::data_local_dir())
}

fn application_directory(platform_directory: Option<PathBuf>) -> Option<PathBuf> {
    if cfg!(test) {
        return Some(std::env::temp_dir().join("arx_runa_unit_tests"));
    }
    resolve_directory(
        platform_directory,
        std::env::var_os(DIRECTORY_OVERRIDE_VARIABLE),
        cfg!(debug_assertions),
    )
}

/// Picks the override in a debug build, and otherwise the app's folder in `platform_directory`.
fn resolve_directory(
    platform_directory: Option<PathBuf>,
    override_directory: Option<OsString>,
    is_debug_build: bool,
) -> Option<PathBuf> {
    match override_directory {
        Some(directory) if is_debug_build && !directory.is_empty() => {
            Some(PathBuf::from(directory))
        }
        _ => platform_directory.map(|directory| directory.join(APPLICATION_DIRECTORY_NAME)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn platform_directory() -> Option<PathBuf> {
        Some(PathBuf::from("platform"))
    }

    #[test]
    fn test_resolve_directory_without_override_uses_platform_directory() {
        assert_eq!(
            resolve_directory(platform_directory(), None, true),
            Some(PathBuf::from("platform").join("arx-runa"))
        );
    }

    #[test]
    fn test_resolve_directory_in_debug_build_uses_override() {
        assert_eq!(
            resolve_directory(platform_directory(), Some("tests".into()), true),
            Some(PathBuf::from("tests"))
        );
    }

    #[test]
    fn test_resolve_directory_in_release_build_ignores_override() {
        assert_eq!(
            resolve_directory(platform_directory(), Some("tests".into()), false),
            Some(PathBuf::from("platform").join("arx-runa"))
        );
    }

    #[test]
    fn test_resolve_directory_with_empty_override_uses_platform_directory() {
        assert_eq!(
            resolve_directory(platform_directory(), Some(OsString::new()), true),
            Some(PathBuf::from("platform").join("arx-runa"))
        );
    }

    #[test]
    fn test_resolve_directory_without_platform_directory_returns_none() {
        assert_eq!(resolve_directory(None, None, true), None);
    }

    #[test]
    fn test_application_directories_in_unit_tests_stay_out_of_the_real_folders() {
        for (used, real) in [
            (data_directory(), dirs::data_dir()),
            (config_directory(), dirs::config_dir()),
            (local_data_directory(), dirs::data_local_dir()),
        ] {
            let used = used.expect("unit tests always have a folder");
            if let Some(real) = real {
                assert!(!used.starts_with(real.join(APPLICATION_DIRECTORY_NAME)));
            }
        }
    }
}
