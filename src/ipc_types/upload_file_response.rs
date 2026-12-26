use serde::Deserialize;

use super::FileEntry;

/// Mirror of `src-tauri/src/ui/types/upload_file_response.rs::UploadFileResponse`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadFileResponse {
    /// The new file in the vault.
    pub file: FileEntry,
    /// The file is a photo that couldn't be read, so its location and camera data is still in it.
    pub metadata_kept: bool,
}
