use serde::Deserialize;

/// Whether a backup became the primary destination.
///
/// Mirror of `src-tauri/src/ui/types/set_primary_result.rs::SetPrimaryResult`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum SetPrimaryResult {
    /// The backup is now the primary destination.
    Changed,
    /// Nothing was changed, because files are missing from the backup.
    FilesMissing {
        /// Number of files that aren't complete in the backup.
        count: u32,
    },
    /// Nothing was changed, because the backup can't be checked for missing files.
    NotChecked,
}
