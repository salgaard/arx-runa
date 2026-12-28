//! Where the app keeps its own files.
//!
//! The real folders hold the developer's own vaults, so tests must stay out of them. Each unit
//! test gets a temporary folder of its own (see `test_directory`), and debug builds use the folder
//! in `ARX_RUNA_DATA_DIR` when it is set, as the e2e tests do. Release builds ignore the variable.

use std::ffi::OsString;
use std::path::PathBuf;

/// Name of the app's folder inside the platform's folders.
const APPLICATION_DIRECTORY_NAME: &str = "arx-runa";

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
    resolve_directory(
        platform_directory,
        override_directory(),
        cfg!(any(test, debug_assertions)),
    )
}

/// Returns the folder in `ARX_RUNA_DATA_DIR`, which moves all of the app's files.
#[cfg(not(test))]
fn override_directory() -> Option<OsString> {
    std::env::var_os("ARX_RUNA_DATA_DIR")
}

/// Returns the app's folder in the folder of the running unit test.
#[cfg(test)]
fn override_directory() -> Option<OsString> {
    let directory = super::test_directory::directory_of_this_test();
    Some(directory.join(APPLICATION_DIRECTORY_NAME).into())
}

/// Picks the override if this build may use it, and otherwise the app's folder in
/// `platform_directory`.
fn resolve_directory(
    platform_directory: Option<PathBuf>,
    override_directory: Option<OsString>,
    may_override: bool,
) -> Option<PathBuf> {
    match override_directory {
        Some(directory) if may_override && !directory.is_empty() => Some(PathBuf::from(directory)),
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

    /// Runs `test` as `#[tokio::test]` does: in a runtime of its own, which stops afterwards.
    fn run_like_a_test<T>(test: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test)
    }

    /// Tests run at the same time, also in several runs, and some files have fixed names.
    #[test]
    fn test_application_directories_of_two_tests_are_different_and_removed_afterwards() {
        let (first, second) = run_like_a_test(async {
            let first = data_directory().unwrap();
            std::fs::create_dir_all(first.join("vaults")).unwrap();
            std::fs::write(first.join("device_id"), "first").unwrap();

            let second = std::thread::spawn(|| {
                run_like_a_test(async {
                    let second = data_directory().unwrap();
                    std::fs::create_dir_all(&second).unwrap();
                    assert!(!second.join("device_id").exists());
                    second
                })
            })
            .join()
            .unwrap();
            assert!(first.join("device_id").exists(), "it is still in use");
            (first, second)
        });

        assert_ne!(first, second);
        assert!(!first.parent().unwrap().exists());
        assert!(!second.parent().unwrap().exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_application_directories_are_the_same_everywhere_in_a_test() {
        let directory = data_directory();

        assert_eq!(
            tokio::spawn(async { data_directory() }).await.unwrap(),
            directory
        );
        assert_eq!(
            tokio::task::spawn_blocking(data_directory).await.unwrap(),
            directory
        );
    }

    #[tokio::test]
    async fn test_application_directories_in_unit_tests_stay_out_of_the_real_folders() {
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
