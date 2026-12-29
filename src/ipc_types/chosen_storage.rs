use serde::Serialize;

/// The storage that the user has chosen. Mirror of `ChosenStorage` in
/// `src-tauri/src/storage/cloud/chosen_storage.rs`, which checks it.
///
/// `DestinationSelector` only makes one when everything is filled in.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChosenStorage {
    /// A folder on this computer, on a drive or on a network share.
    Folder { path: String },
    /// A storage that rclone signs in to.
    Cloud {
        /// One section of an rclone config. It has the login.
        login: String,
        /// Empty if this provider has no buckets.
        bucket: String,
        /// Empty for the top folder.
        folder: String,
    },
}

/// Leaves out the login.
impl std::fmt::Debug for ChosenStorage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Folder { .. } => "Folder",
            Self::Cloud { .. } => "Cloud",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ChosenStorage;

    #[test]
    fn test_chosen_storage_has_the_shape_that_the_backend_reads() {
        let folder = ChosenStorage::Folder {
            path: "/vault".into(),
        };
        let cloud = ChosenStorage::Cloud {
            login: "[a]".into(),
            bucket: "b".into(),
            folder: "c".into(),
        };
        assert_eq!(
            serde_json::to_value([folder, cloud]).unwrap(),
            serde_json::json!([
                { "kind": "folder", "path": "/vault" },
                { "kind": "cloud", "login": "[a]", "bucket": "b", "folder": "c" },
            ])
        );
    }
}
