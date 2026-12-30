//! The login of a storage. It has the same form everywhere: in the database, in the window and for rclone.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroize;

/// The setting with rclone's name for the kind of storage, such as `drive`.
const TYPE: &str = "type";

/// The types of rclone that keep every file in a bucket (`rclone backend features` says
/// `BucketBased`), with their short names.
const TYPES_WITH_BUCKETS: [&str; 13] = [
    "azureblob",
    "b2",
    "gcs",
    "google cloud storage",
    "internetarchive",
    "oos",
    "oracleobjectstorage",
    "qingstor",
    "s3",
    // Its shares take the place of buckets.
    "smb",
    "storj",
    "swift",
    "tardigrade",
];

/// Why a text or a list of settings isn't a login.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LoginError {
    #[error("the login has no type")]
    TypeMissing,
    #[error("this isn't one section of an rclone config")]
    NotOneSection,
}

/// What rclone needs to connect to a storage: the kind of storage and its settings, often with a secret.
///
/// It is saved as JSON, with the same names and values as rclone's own `config dump`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<String, String>")]
pub struct Login(BTreeMap<String, String>);

impl Login {
    /// Makes a login from the kind of storage and its settings.
    pub(crate) fn new<const COUNT: usize>(
        storage_type: &str,
        settings: [(&str, &str); COUNT],
    ) -> Self {
        let settings = settings
            .into_iter()
            .chain([(TYPE, storage_type)])
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        Self(settings.collect())
    }

    /// For a folder on this computer or on a drive, which has no login.
    pub(crate) fn for_folder() -> Self {
        // Otherwise rclone puts other characters in the place of some, also in the path of the folder,
        // and saves the files in another folder than the one that was chosen and checked.
        Self::new("local", [("encoding", "Raw")])
    }

    /// Reads one section of an rclone config, which the user has pasted: `[name]`, and then lines with
    /// `setting = value`. Like rclone, it also takes `setting: value`, and a value between `` ` `` or `"""`.
    ///
    /// # Errors
    /// If it isn't exactly one section with a type.
    pub(crate) fn from_section(section: &str) -> Result<Self, LoginError> {
        let mut lines = section
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']));
        let is_name = |line: &str| line.len() > 2 && line.starts_with('[') && line.ends_with(']');
        if !lines.next().is_some_and(is_name) {
            return Err(LoginError::NotOneSection);
        }
        let mut settings = BTreeMap::new();
        for line in lines {
            // A second section has neither of the two in its name.
            let (name, value) = line
                .split_once(['=', ':'])
                .ok_or(LoginError::NotOneSection)?;
            let value = value.trim();
            let mut quotes = ["`", "\"\"\""].into_iter();
            let quoted = quotes.find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote));
            settings.insert(name.trim().to_owned(), quoted.unwrap_or(value).to_owned());
        }
        Self::try_from(settings)
    }

    /// Returns rclone's name for the kind of storage, such as `drive`.
    pub(crate) fn storage_type(&self) -> &str {
        self.get(TYPE).unwrap_or_default()
    }

    /// Returns a setting, or `None` if it is missing or empty.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    /// Takes over a setting from another login. Without one there, it is removed.
    pub(crate) fn take_over(&mut self, name: &str, other: &Login) {
        let old_value = match other.0.get(name) {
            Some(value) => self.0.insert(name.to_owned(), value.clone()),
            None => self.0.remove(name),
        };
        old_value.unwrap_or_default().zeroize();
    }

    /// Returns all settings.
    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (&**name, &**value))
    }

    /// Returns whether this kind of storage keeps every file in a bucket.
    pub(crate) fn has_buckets(&self) -> bool {
        TYPES_WITH_BUCKETS.contains(&self.storage_type())
    }
}

impl TryFrom<BTreeMap<String, String>> for Login {
    type Error = LoginError;

    fn try_from(settings: BTreeMap<String, String>) -> Result<Self, Self::Error> {
        let login = Self(settings);
        if login.storage_type().is_empty() {
            return Err(LoginError::TypeMissing);
        }
        Ok(login)
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        self.0.values_mut().for_each(Zeroize::zeroize);
    }
}

/// Removes the logins that version 0.1.10 and older wrote into the vault's own folder during a backup, for a receipt
/// and to check a new login. They stayed there if the app was stopped, and nothing else removes them any more.
pub(crate) async fn remove_old_login_files(staging_dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(staging_dir).await else {
        // A new vault doesn't have the folder yet.
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "conf")
            && let Err(error) = tokio::fs::remove_file(&path).await
        {
            tracing::warn!(%error, "could not remove an old login file");
        }
    }
}

/// Only shows the kind of storage.
impl std::fmt::Debug for Login {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Login")
            .field(TYPE, &self.storage_type())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::{Login, LoginError};
    use crate::tests::bundled_rclone::bundled_rclone;

    /// What a user finds in `rclone.conf`. A value can have every character, also `=`.
    #[test]
    fn test_pasted_section_becomes_a_login() {
        let section = "\n# my storage\n[my storage]\r\ntype = drive\n; old\nclient_id=id\n\
                       token = {\"access_token\":\"a=b\"}\nroot_folder_id = \n";
        let login = Login::from_section(section).unwrap();

        let expected = [
            ("client_id", "id"),
            ("token", r#"{"access_token":"a=b"}"#),
            ("root_folder_id", ""),
        ];
        assert_eq!(login, Login::new("drive", expected));
        assert_eq!(login.get("root_folder_id"), None);
    }

    /// Somebody can also have written the section by hand. rclone accepts more than it writes.
    #[test]
    fn test_pasted_section_is_read_like_rclone_reads_it() {
        let section = "[mine]\ntype : sftp\nhost: nas\nuser = `me`\n\
                       key_file = \"\"\"C:\\a b\"\"\"\npass=a:b=c\nport = \"22\"\nshell_type = `\n";
        let directory = tempfile::tempdir().unwrap();
        let config_path = directory.path().join("rclone.conf");
        std::fs::write(&config_path, section).unwrap();
        let output = std::process::Command::new(bundled_rclone())
            .args(["config", "dump", "--config"])
            .arg(&config_path)
            .output()
            .unwrap();
        let dump: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

        let login = Login::from_section(section).unwrap();
        assert_eq!(serde_json::to_value(&login).unwrap(), dump["mine"]);
        assert_eq!(login.get("user"), Some("me"));
    }

    #[test]
    fn test_other_texts_are_not_a_login() {
        for (section, expected) in [
            ("", LoginError::NotOneSection),
            ("type = drive", LoginError::NotOneSection),
            ("[]\ntype = drive", LoginError::NotOneSection),
            (
                "[a]\ntype = drive\n[b]\ntype = b2",
                LoginError::NotOneSection,
            ),
            ("[a]\ntype = drive\nsomething", LoginError::NotOneSection),
            ("[a]\nclient_id = id", LoginError::TypeMissing),
            ("[a]\ntype =", LoginError::TypeMissing),
        ] {
            assert_eq!(Login::from_section(section), Err(expected), "{section:?}");
        }
    }

    #[test]
    fn test_login_is_saved_as_json_like_the_one_of_rclone() {
        let login = Login::new("b2", [("account", "id"), ("key", "secret")]);
        let json = serde_json::to_string(&login).unwrap();
        assert_eq!(json, r#"{"account":"id","key":"secret","type":"b2"}"#);
        assert_eq!(serde_json::from_str::<Login>(&json).unwrap(), login);
        assert!(serde_json::from_str::<Login>(r#"{"account":"id"}"#).is_err());
    }

    #[test]
    fn test_debug_output_hides_all_settings() {
        let login = Login::new("b2", [("account", "id"), ("key", "secret")]);
        assert_eq!(format!("{login:?}"), r#"Login { type: "b2", .. }"#);
    }
}
