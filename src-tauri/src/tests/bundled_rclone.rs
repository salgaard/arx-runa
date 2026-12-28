//! The rclone in `src-tauri/bin`, for the tests that need a real one.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The versions that `scripts/download-tools.js` downloads: for developers, the CI and the releases.
const TOOLS: &str = include_str!("../../../scripts/tools.json");

/// Returns the rclone in `src-tauri/bin`, which the build also puts in the app.
///
/// Panics if it isn't there, or if it is another version than the releases have, because then a test
/// would say nothing about the released app.
pub(crate) fn bundled_rclone() -> PathBuf {
    static CHECKED: OnceLock<PathBuf> = OnceLock::new();
    CHECKED
        .get_or_init(|| {
            let rclone = Path::new(env!("CARGO_MANIFEST_DIR")).join("bin").join(format!(
                "rclone-{}{}",
                env!("TAURI_ENV_TARGET_TRIPLE"),
                std::env::consts::EXE_SUFFIX
            ));
            let tools: serde_json::Value = serde_json::from_str(TOOLS).unwrap();
            let expected = format!("rclone v{}", tools["rclone"]["version"].as_str().unwrap());

            // An empty file doesn't have to give an error: Linux can run it, and then there is no output.
            let output = Command::new(&rclone).arg("version").output();
            let output = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
            let version = output.as_ref().map(|output| output.lines().next().unwrap_or_default());
            assert!(
                version.as_ref().is_ok_and(|version| *version == expected),
                "{} must be {expected}, but it gives {version:?}. Run: node scripts/download-tools.js rclone",
                rclone.display()
            );
            rclone
        })
        .clone()
}
