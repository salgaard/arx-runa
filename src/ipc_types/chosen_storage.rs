use serde::Serialize;

use super::Login;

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
        login: ChosenLogin,
        /// Empty if this provider has no buckets.
        bucket: String,
        /// Empty for the top folder.
        folder: String,
    },
}

/// The login for a storage. Mirror of `ChosenLogin` in `src-tauri/src/storage/cloud/chosen_storage.rs`.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ChosenLogin {
    /// From a sign-in, or from the fields of the form.
    Settings(Login),
    /// One section of an rclone config, which the user has pasted.
    PastedSection(String),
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
    use super::{ChosenLogin, ChosenStorage, Login};

    #[test]
    fn test_chosen_storage_has_the_shape_that_the_backend_reads() {
        let folder = ChosenStorage::Folder {
            path: "/vault".into(),
        };
        let cloud = |login| ChosenStorage::Cloud {
            login,
            bucket: "b".into(),
            folder: "c".into(),
        };
        let settings = ChosenLogin::Settings(Login::new("b2", [("key", "k")]));
        let pasted = ChosenLogin::PastedSection("[a]".into());
        assert_eq!(
            serde_json::to_value([folder, cloud(settings), cloud(pasted)]).unwrap(),
            serde_json::json!([
                { "kind": "folder", "path": "/vault" },
                { "kind": "cloud", "login": { "type": "b2", "key": "k" }, "bucket": "b", "folder": "c" },
                { "kind": "cloud", "login": "[a]", "bucket": "b", "folder": "c" },
            ])
        );
    }
}
