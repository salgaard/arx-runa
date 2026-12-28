//! Gives each unit test a folder of its own, for the app's files and everything else it saves.
//!
//! Some of the app's files have fixed names. With one folder for all tests, tests that run at the
//! same time would change each other's files, also when they belong to different test runs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::runtime::{Handle, Id};

/// The folders of the tests that are running now.
static DIRECTORIES: LazyLock<Mutex<HashMap<Id, PathBuf>>> = LazyLock::new(Mutex::default);

/// Returns the folder of the test that calls it. The folder is removed when the test is done.
///
/// Each `#[tokio::test]` has a runtime of its own, and that is how the tests are told apart. So a
/// test gets the same folder in all of its tasks, also in `spawn_blocking`.
///
/// # Panics
/// Outside a tokio runtime, because it can't know there which test it is.
pub(crate) fn directory_of_this_test() -> PathBuf {
    let runtime =
        Handle::try_current().expect("a test that saves files here must be a `#[tokio::test]`");

    let directory = {
        let mut directories = lock_directories();
        if let Some(path) = directories.get(&runtime.id()) {
            return path.clone();
        }
        let directory = tempfile::Builder::new()
            .prefix("arx_runa_unit_test_")
            .tempdir()
            .expect("the test's folder must be created");
        directories.insert(runtime.id(), directory.path().to_path_buf());
        directory
    };

    let path = directory.path().to_path_buf();
    let test_directory = TestDirectory {
        runtime_id: runtime.id(),
        directory,
    };
    // A runtime drops its tasks when it stops. So this one, which never ends by itself, keeps the
    // folder for exactly as long as the test runs, also when the test fails.
    runtime.spawn(async move {
        let _test_directory = test_directory;
        std::future::pending::<()>().await;
    });
    path
}

/// Removes the folder when it is dropped, and forgets it, because a new runtime can get the same
/// ID as one that has stopped.
struct TestDirectory {
    runtime_id: Id,
    directory: tempfile::TempDir,
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        lock_directories().remove(&self.runtime_id);
        // Windows doesn't remove a folder with an open database, and the runtime can still be busy
        // stopping the task that has it open.
        for _ in 0..20 {
            if std::fs::remove_dir_all(self.directory.path()).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn lock_directories() -> MutexGuard<'static, HashMap<Id, PathBuf>> {
    DIRECTORIES.lock().unwrap_or_else(PoisonError::into_inner)
}
