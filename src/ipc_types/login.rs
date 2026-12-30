use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// The settings that rclone needs to sign in to a storage, with the kind of storage as `type`. Mirror of `Login` in
/// `src-tauri/src/storage/cloud/login.rs`.
///
/// It has no `Debug`, so that it can't get into a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Login(BTreeMap<String, String>);

impl Login {
    /// `storage_type` is rclone's name for the kind of storage.
    pub fn new<const N: usize>(storage_type: &str, settings: [(&str, &str); N]) -> Self {
        let settings = settings
            .into_iter()
            .chain([("type", storage_type)])
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        Self(settings.collect())
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        self.0.values_mut().for_each(Zeroize::zeroize);
    }
}
