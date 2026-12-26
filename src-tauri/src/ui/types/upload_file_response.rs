//! Upload file response type.

use serde::Serialize;

use super::FileEntry;

/// Response returned from a successful `upload_file` invocation.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadFileResponse {
    /// The new file in the vault.
    pub file: FileEntry,
    /// The file is a photo that couldn't be read, so its location and camera data is still in it.
    pub metadata_kept: bool,
}
