//! Destination session persistence helpers backed by SQLCipher.

use serde::{Deserialize, Serialize};

use super::login::Login;
use crate::storage::error::StorageError;
use crate::storage::sqlcipher::{DestinationSessionRow, SqlCipherMetadataStore};

/// Destination type persisted in `destination_sessions.destination_type`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum DestinationType {
    Cloud,
    /// A folder on this computer, on a drive or on a network share.
    LocalPath,
}

impl DestinationType {
    fn as_sql_tag(&self) -> &'static str {
        match self {
            Self::Cloud => "cloud",
            Self::LocalPath => "local_path",
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn from_sql_tag(tag: &str) -> Result<Self, StorageError> {
        match tag {
            "cloud" => Ok(Self::Cloud),
            // Versions up to 0.1.10 had an option of its own for drives, which did the same.
            "local_path" | "external_drive" => Ok(Self::LocalPath),
            _ => Err(StorageError::Database(format!(
                "invalid destination_type tag: {tag}"
            ))),
        }
    }
}

/// Session-scoped destination configuration.
#[derive(Debug, Clone)]
pub struct DestinationSession {
    pub destination_id: String,
    pub label: String,
    pub destination_type: DestinationType,
    pub login: Login,
    pub bucket: String,
    pub path_prefix: String,
    pub is_primary: bool,
    /// The device that has this folder, because backups to it only run there. `None` for a cloud, and
    /// for the primary folder of a vault from version 0.1.10 or older.
    pub device_id: Option<String>,
}

impl DestinationSession {
    /// Returns rclone's name for the kind of cloud, such as `drive`. `None` for a folder.
    pub(crate) fn rclone_type(&self) -> Option<&str> {
        match self.destination_type {
            DestinationType::Cloud => Some(self.login.storage_type()),
            DestinationType::LocalPath => None,
        }
    }

    /// Returns what kind of storage this is, in words for the user.
    pub(crate) fn storage_name(&self) -> String {
        match self.rclone_type() {
            None => "Folder or drive".to_owned(),
            Some("b2") => "Backblaze B2".to_owned(),
            Some("drive") => "Google Drive".to_owned(),
            Some("onedrive") => "OneDrive".to_owned(),
            Some(other) => format!("Rclone ({other})"),
        }
    }
}

/// Returns a login as it is saved in the vault's database.
fn login_to_save(login: &Login) -> Result<String, StorageError> {
    serde_json::to_string(login).map_err(|error| StorageError::Database(error.to_string()))
}

/// Inserts one destination session row.
pub async fn insert_destination_session(
    store: &SqlCipherMetadataStore,
    session: &DestinationSession,
) -> Result<(), StorageError> {
    store
        .insert_destination_session(
            session.destination_id.clone(),
            session.label.clone(),
            session.destination_type.as_sql_tag().to_owned(),
            login_to_save(&session.login)?,
            session.bucket.clone(),
            session.path_prefix.clone(),
            session.is_primary,
            session.device_id.clone(),
        )
        .await
}

/// Lists all destination sessions in created-at order.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn list_destination_sessions(
    store: &SqlCipherMetadataStore,
) -> Result<Vec<DestinationSession>, StorageError> {
    let rows = store.list_destination_sessions().await?;
    rows.into_iter().map(destination_session_from_row).collect()
}

/// Returns the primary destination session when present.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn get_primary_destination(
    store: &SqlCipherMetadataStore,
) -> Result<Option<DestinationSession>, StorageError> {
    store
        .get_primary_destination()
        .await?
        .map(destination_session_from_row)
        .transpose()
}

/// Deletes a destination session by ID.
pub async fn delete_destination_session(
    store: &SqlCipherMetadataStore,
    destination_id: &str,
) -> Result<(), StorageError> {
    store
        .delete_destination_session(destination_id.to_owned())
        .await
}

/// Atomically promotes the given destination to primary, demoting all others.
///
/// Returns `StorageError::NotFound` if `destination_id` does not exist.
pub async fn set_primary_destination(
    store: &SqlCipherMetadataStore,
    destination_id: &str,
) -> Result<(), StorageError> {
    store
        .swap_primary_destination(destination_id.to_owned())
        .await
}

/// Saves the session's login as the new one of an existing destination.
pub async fn update_destination_login(
    store: &SqlCipherMetadataStore,
    session: &DestinationSession,
) -> Result<(), StorageError> {
    let login = login_to_save(&session.login)?;
    store
        .update_destination_login(session.destination_id.clone(), login)
        .await
}

fn destination_session_from_row(
    row: DestinationSessionRow,
) -> Result<DestinationSession, StorageError> {
    let destination_type = DestinationType::from_sql_tag(&row.destination_type)?;
    let login = match destination_type {
        DestinationType::LocalPath => Login::for_folder(),
        // Not with the error's own text, because that can have a part of the login in it.
        DestinationType::Cloud => serde_json::from_str(&row.login)
            .map_err(|_| StorageError::Database("a saved login can't be read".to_owned()))?,
    };
    Ok(DestinationSession {
        destination_id: row.destination_id,
        label: row.label,
        destination_type,
        login,
        bucket: row.bucket,
        path_prefix: row.path_prefix,
        is_primary: row.is_primary,
        device_id: row.device_id,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;
    use uuid::Uuid;

    use super::{
        DestinationSession, DestinationType, delete_destination_session, get_primary_destination,
        insert_destination_session, list_destination_sessions, update_destination_login,
    };
    use crate::storage::cloud::login::Login;
    use crate::storage::error::StorageError;
    use crate::storage::sqlcipher::SqlCipherMetadataStore;

    fn sample_session(id: &str, is_primary: bool) -> DestinationSession {
        DestinationSession {
            destination_id: id.to_owned(),
            label: format!("dest-{id}"),
            destination_type: DestinationType::Cloud,
            login: Login::new("s3", [("access_key_id", id)]),
            bucket: "bucket".to_owned(),
            path_prefix: "vault".to_owned(),
            is_primary,
            device_id: None,
        }
    }

    async fn create_store() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        SqlCipherMetadataStore,
    ) {
        let directory = tempdir().expect("tempdir should be created");
        let db_path = directory.path().join("manifest.db");
        let store =
            SqlCipherMetadataStore::create(&db_path, &[9u8; 32], Uuid::new_v4(), 4_194_304, false)
                .await
                .expect("store should be created");
        (directory, db_path, store)
    }

    #[tokio::test]
    async fn test_destination_session_insert_and_list_round_trip() {
        let (_directory, _db_path, store) = create_store().await;
        insert_destination_session(&store, &sample_session("one", true))
            .await
            .expect("insert should succeed");

        let sessions = list_destination_sessions(&store)
            .await
            .expect("list should succeed");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].destination_id, "one");
        assert!(sessions[0].is_primary);
    }

    #[tokio::test]
    async fn test_update_destination_login_changes_only_that_login() {
        let (_directory, _db_path, store) = create_store().await;
        for session in [sample_session("one", true), sample_session("two", false)] {
            insert_destination_session(&store, &session).await.unwrap();
        }

        let mut session = sample_session("one", true);
        session.login = Login::new("drive", [("token", "new")]);
        update_destination_login(&store, &session).await.unwrap();

        let sessions = list_destination_sessions(&store).await.unwrap();
        let login = |id: &str| {
            let session = sessions.iter().find(|s| s.destination_id == id).unwrap();
            session.login.clone()
        };
        assert_eq!(login("one"), session.login);
        assert_eq!(login("two"), sample_session("two", false).login);

        let missing = update_destination_login(&store, &sample_session("three", false)).await;
        assert!(matches!(missing, Err(StorageError::NotFound)));
    }

    #[tokio::test]
    async fn test_destination_session_type_tag_round_trip() {
        let (_directory, _db_path, store) = create_store().await;
        let mut session = sample_session("two", false);
        session.destination_type = DestinationType::LocalPath;
        insert_destination_session(&store, &session)
            .await
            .expect("insert should succeed");

        let sessions = list_destination_sessions(&store).await.unwrap();
        assert_eq!(sessions[0].destination_type, DestinationType::LocalPath);
        assert!(!sessions[0].is_primary);
    }

    #[test]
    fn test_external_drive_of_an_older_version_is_a_folder() {
        let destination_type = DestinationType::from_sql_tag("external_drive").unwrap();
        assert_eq!(destination_type, DestinationType::LocalPath);
        assert!(DestinationType::from_sql_tag("floppy").is_err());
    }

    #[test]
    fn test_storage_name_says_what_kind_of_storage_it_is() {
        let mut session = sample_session("one", true);
        for (storage_type, expected) in [
            ("b2", "Backblaze B2"),
            ("drive", "Google Drive"),
            ("onedrive", "OneDrive"),
            ("s3", "Rclone (s3)"),
        ] {
            session.login = Login::new(storage_type, []);
            assert_eq!(session.storage_name(), expected);
        }
        session.destination_type = DestinationType::LocalPath;
        assert_eq!(session.storage_name(), "Folder or drive");
    }

    #[tokio::test]
    async fn test_destination_session_duplicate_primary_is_rejected() {
        let (_directory, _db_path, store) = create_store().await;
        insert_destination_session(&store, &sample_session("one", true))
            .await
            .expect("first insert should succeed");

        let result = insert_destination_session(&store, &sample_session("two", true)).await;
        assert!(matches!(result, Err(StorageError::ConstraintViolation(_))));
    }

    #[tokio::test]
    async fn test_destination_session_get_primary_returns_expected_row() {
        let (_directory, _db_path, store) = create_store().await;
        insert_destination_session(&store, &sample_session("one", true))
            .await
            .expect("insert should succeed");

        let primary = get_primary_destination(&store)
            .await
            .expect("get should succeed")
            .expect("primary should exist");
        assert_eq!(primary.destination_id, "one");
        assert_eq!(primary.destination_type, DestinationType::Cloud);
    }

    #[tokio::test]
    async fn test_destination_session_delete_is_idempotent() {
        let (_directory, _db_path, store) = create_store().await;
        delete_destination_session(&store, "missing")
            .await
            .expect("delete should be idempotent");
    }

    #[tokio::test]
    async fn test_destination_session_sqlcipher_encryption_blocks_plain_sqlite_reads() {
        let (_directory, db_path, store) = create_store().await;
        insert_destination_session(&store, &sample_session("one", true))
            .await
            .expect("insert should succeed");

        let raw_conn = rusqlite::Connection::open(db_path).expect("raw sqlite open should succeed");
        let result: Result<String, rusqlite::Error> = raw_conn.query_row(
            "SELECT login FROM destination_sessions LIMIT 1",
            [],
            |row| row.get(0),
        );
        assert!(result.is_err());
    }

    /// Someone who opens the vault's list must not see the login in an error.
    #[tokio::test]
    async fn test_login_that_can_not_be_read_is_an_error_without_the_login() {
        let (_directory, _db_path, store) = create_store().await;
        insert_destination_session(&store, &sample_session("one", true))
            .await
            .unwrap();
        store
            .update_destination_login("one".to_owned(), "hidden-secret".to_owned())
            .await
            .unwrap();

        let error = list_destination_sessions(&store).await.unwrap_err();
        assert!(!format!("{error:?}").contains("hidden-secret"), "{error:?}");
    }
}
