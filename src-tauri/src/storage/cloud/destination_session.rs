//! Destination session persistence helpers backed by SQLCipher.

use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use tokio::io::AsyncWriteExt;
use zeroize::Zeroizing;

use super::remote_path::validate_remote_name;
use crate::storage::cloud::CloudTransportError;
use crate::storage::error::StorageError;
use crate::storage::sqlcipher::{DestinationSessionRow, SqlCipherMetadataStore};
use crate::storage::staging;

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

/// Backup policy persisted in `destination_sessions.backup_mode`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum BackupSyncMode {
    Mirror,
    Accumulating,
}

impl BackupSyncMode {
    fn as_sql_tag(&self) -> &'static str {
        match self {
            Self::Mirror => "mirror",
            Self::Accumulating => "accumulating",
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn from_optional_sql_tag(tag: Option<String>) -> Result<Option<Self>, StorageError> {
        match tag.as_deref() {
            Some("mirror") => Ok(Some(Self::Mirror)),
            Some("accumulating") => Ok(Some(Self::Accumulating)),
            Some(other) => Err(StorageError::Database(format!(
                "invalid backup_mode tag: {other}"
            ))),
            None => Ok(None),
        }
    }
}

/// Session-scoped destination configuration.
#[derive(Clone, Serialize, Deserialize)]
pub struct DestinationSession {
    pub destination_id: String,
    pub label: String,
    pub destination_type: DestinationType,
    pub rclone_remote_name: String,
    pub rclone_config_blob: String,
    pub bucket: String,
    pub path_prefix: String,
    pub is_primary: bool,
    pub backup_mode: Option<BackupSyncMode>,
    /// The device that has this folder, because backups to it only run there. `None` for a cloud, and
    /// for the primary folder of a vault from version 0.1.10 or older.
    pub device_id: Option<String>,
}

impl DestinationSession {
    /// Returns rclone's name for the kind of cloud, such as `drive`. `None` for a folder.
    pub(crate) fn rclone_type(&self) -> Option<String> {
        rclone_type_of(&self.rclone_config_blob)
    }

    /// Returns what kind of storage this is, in words for the user.
    pub(crate) fn storage_name(&self) -> String {
        match (&self.destination_type, self.rclone_type().as_deref()) {
            (DestinationType::LocalPath, _) => "Folder or drive".to_owned(),
            (DestinationType::Cloud, Some("b2")) => "Backblaze B2".to_owned(),
            (DestinationType::Cloud, Some("drive")) => "Google Drive".to_owned(),
            (DestinationType::Cloud, Some("onedrive")) => "OneDrive".to_owned(),
            (DestinationType::Cloud, Some(other)) => format!("Rclone ({other})"),
            (DestinationType::Cloud, None) => "Rclone".to_owned(),
        }
    }
}

/// Returns the type in a section of an rclone config, such as `drive` or `b2`.
pub(crate) fn rclone_type_of(rclone_config: &str) -> Option<String> {
    rclone_config
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "type")
        .map(|(_, value)| value.trim().to_owned())
        .filter(|rclone_type| !rclone_type.is_empty())
}

impl std::fmt::Debug for DestinationSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DestinationSession")
            .field("destination_id", &self.destination_id)
            .field("label", &self.label)
            .field("destination_type", &self.destination_type)
            .field("rclone_remote_name", &self.rclone_remote_name)
            .field("rclone_config_blob", &"<redacted>")
            .field("bucket", &self.bucket)
            .field("path_prefix", &self.path_prefix)
            .field("is_primary", &self.is_primary)
            .field("backup_mode", &self.backup_mode)
            .field("device_id", &self.device_id)
            .finish()
    }
}

/// Public destination session shape that excludes credential-bearing configuration blobs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DestinationSessionPublic {
    pub destination_id: String,
    pub label: String,
    pub destination_type: DestinationType,
    pub rclone_remote_name: String,
    pub bucket: String,
    pub path_prefix: String,
    pub is_primary: bool,
    pub backup_mode: Option<BackupSyncMode>,
}

impl From<&DestinationSession> for DestinationSessionPublic {
    fn from(value: &DestinationSession) -> Self {
        Self {
            destination_id: value.destination_id.clone(),
            label: value.label.clone(),
            destination_type: value.destination_type.clone(),
            rclone_remote_name: value.rclone_remote_name.clone(),
            bucket: value.bucket.clone(),
            path_prefix: value.path_prefix.clone(),
            is_primary: value.is_primary,
            backup_mode: value.backup_mode.clone(),
        }
    }
}

/// Inserts one destination session row.
pub async fn insert_destination_session(
    store: &SqlCipherMetadataStore,
    session: &DestinationSession,
) -> Result<(), StorageError> {
    let mut session = session.clone();
    if session.destination_type == DestinationType::Cloud {
        session.rclone_config_blob = validate_single_remote_stanza(
            &session.rclone_config_blob,
            &session.rclone_remote_name,
        )?;
    }
    store
        .insert_destination_session(
            session.destination_id,
            session.label,
            session.destination_type.as_sql_tag().to_owned(),
            session.rclone_remote_name,
            session.rclone_config_blob,
            session.bucket,
            session.path_prefix,
            session.is_primary,
            session
                .backup_mode
                .as_ref()
                .map(BackupSyncMode::as_sql_tag)
                .map(str::to_owned),
            session.device_id,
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

/// Saves the session's `rclone_config_blob` as the new login of an existing destination.
pub async fn update_destination_login(
    store: &SqlCipherMetadataStore,
    session: &DestinationSession,
) -> Result<(), StorageError> {
    let rclone_config_blob =
        validate_single_remote_stanza(&session.rclone_config_blob, &session.rclone_remote_name)?;
    store
        .update_destination_rclone_config(session.destination_id.clone(), rclone_config_blob)
        .await
}

/// Builds a session-lived `rclone.conf` from all stored destination sessions.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn build_session_rclone_conf(
    store: &SqlCipherMetadataStore,
    output_path: &Path,
) -> Result<(), CloudTransportError> {
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let sessions = list_destination_sessions(store)
        .await
        .map_err(map_storage_error)?;
    let mut concatenated = Zeroizing::new(String::new());
    for session in sessions.iter() {
        if !concatenated.is_empty() && !concatenated.ends_with('\n') {
            concatenated.push('\n');
        }
        let stanza = Zeroizing::new(connection_config(session).map_err(map_storage_error)?);
        concatenated.push_str(&stanza);
        if !concatenated.ends_with('\n') {
            concatenated.push('\n');
        }
    }

    staging::write_owner_only(output_path, concatenated.as_bytes())
        .await
        .map_err(map_storage_error)?;
    Ok(())
}

/// Creates a process-owned restricted temporary directory for the session-lived `rclone.conf`.
///
/// The directory is named `arx-runa-<16 random hex chars>` inside the OS temp dir and is
/// created with permissions that allow access only to the current process owner:
/// - Unix: mode `0700`
/// - Windows: owner-only DACL (including SYSTEM and Built-in Administrators for compatibility)
///
/// Returns the path to the created directory. The caller is responsible for placing
/// `rclone.conf` inside it and for removing the directory (via [`tokio::fs::remove_dir`])
/// after the session ends.
pub(crate) async fn create_session_rclone_dir() -> Result<std::path::PathBuf, CloudTransportError> {
    let raw: [u8; 8] = rand::random();
    let suffix = hex::encode(raw);
    let dir = std::env::temp_dir().join(format!("arx-runa-{suffix}"));

    tokio::fs::create_dir(&dir).await?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_clone = dir.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::set_permissions(&dir_clone, std::fs::Permissions::from_mode(0o700))
        })
        .await
        .map_err(|e| CloudTransportError::IoError(std::io::Error::other(e)))??;
    }

    #[cfg(windows)]
    {
        let dir_clone = dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::platform::permissions::apply_owner_only_acl_windows(&dir_clone)
        })
        .await
        .map_err(|e| CloudTransportError::IoError(std::io::Error::other(e)))??;
    }

    Ok(dir)
}

/// A temporary folder for an `rclone.conf` that is only needed during one operation.
///
/// Dropping it wipes and removes the file and the folder, so the login in it doesn't stay
/// behind when the operation fails or is cancelled halfway.
pub(crate) struct TemporaryRcloneConfig {
    directory: std::path::PathBuf,
}

impl TemporaryRcloneConfig {
    /// Creates the folder. The caller writes the config to [`Self::path`].
    pub(crate) async fn create() -> Result<Self, CloudTransportError> {
        Ok(Self {
            directory: create_session_rclone_dir().await?,
        })
    }

    /// Where the `rclone.conf` belongs.
    pub(crate) fn path(&self) -> std::path::PathBuf {
        self.directory.join("rclone.conf")
    }

    fn remove(&self) -> std::io::Result<()> {
        let path = self.path();
        if let Ok(metadata) = std::fs::metadata(&path) {
            std::fs::write(&path, vec![0u8; metadata.len() as usize])?;
            std::fs::remove_file(&path)?;
        }
        std::fs::remove_dir_all(&self.directory)
    }
}

impl Drop for TemporaryRcloneConfig {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            tracing::warn!(error = %error, "failed to remove a temporary rclone config");
        }
    }
}

/// Overwrites and removes a session-lived `rclone.conf`.
pub async fn destroy_session_rclone_conf(path: &Path) -> Result<(), CloudTransportError> {
    let path_buf = path.to_path_buf();
    let metadata = match tokio::fs::metadata(&path_buf).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(CloudTransportError::IoError(error)),
    };

    let size = metadata.len() as usize;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&path_buf)
        .await?;
    if size > 0 {
        let zeros = vec![0u8; size];
        file.write_all(&zeros).await?;
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);

    match tokio::fs::remove_file(&path_buf).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CloudTransportError::IoError(error)),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn map_storage_error(error: StorageError) -> CloudTransportError {
    CloudTransportError::Other(error.to_string())
}

fn destination_session_from_row(
    row: DestinationSessionRow,
) -> Result<DestinationSession, StorageError> {
    let destination_type = DestinationType::from_sql_tag(&row.destination_type)?;
    let backup_mode = BackupSyncMode::from_optional_sql_tag(row.backup_mode)?;
    Ok(DestinationSession {
        destination_id: row.destination_id,
        label: row.label,
        destination_type,
        rclone_remote_name: row.rclone_remote_name,
        rclone_config_blob: row.rclone_config_blob,
        bucket: row.bucket,
        path_prefix: row.path_prefix,
        is_primary: row.is_primary,
        backup_mode,
        device_id: row.device_id,
    })
}

fn stanza_header_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?m)^\s*\[([^\]\r\n]+)\]\s*$").expect("stanza-header regex should compile")
    })
}

/// Returns the rclone config that connects to this storage. A folder or drive has no login, so its
/// config is made here.
pub(crate) fn connection_config(destination: &DestinationSession) -> Result<String, StorageError> {
    let remote_name = &destination.rclone_remote_name;
    match destination.destination_type {
        DestinationType::LocalPath => {
            validate_remote_name(remote_name)
                .map_err(|error| StorageError::ConstraintViolation(error.to_string()))?;
            // Otherwise rclone puts other characters in the place of some, also in the path of the folder,
            // and saves the files in another folder than the one that was chosen and checked.
            Ok(format!("[{remote_name}]\ntype = local\nencoding = Raw\n"))
        }
        DestinationType::Cloud => {
            validate_single_remote_stanza(&destination.rclone_config_blob, remote_name)
        }
    }
}

pub(crate) fn validate_single_remote_stanza(
    rclone_config_blob: &str,
    expected_remote_name: &str,
) -> Result<String, StorageError> {
    if rclone_config_blob.trim().is_empty() {
        return Err(StorageError::ConstraintViolation(
            "rclone_config_blob must contain exactly one remote stanza".to_owned(),
        ));
    }

    let re = stanza_header_regex();
    let mut headers = re.captures_iter(rclone_config_blob);
    headers.next().ok_or_else(|| {
        StorageError::ConstraintViolation(
            "rclone_config_blob must contain exactly one remote stanza header".to_owned(),
        )
    })?;

    if headers.next().is_some() {
        return Err(StorageError::ConstraintViolation(
            "rclone_config_blob must not contain multiple remote stanzas".to_owned(),
        ));
    }

    // Rewrite the stanza header to the backend-assigned remote name so the stored
    // blob is always consistent with `rclone_remote_name`, regardless of what the
    // frontend placed in the header.
    let rewritten = re
        .replacen(
            rclone_config_blob,
            1,
            format!("[{expected_remote_name}]").as_str(),
        )
        .into_owned();
    let mut normalised = rewritten.trim_end().to_owned();
    normalised.push('\n');
    Ok(normalised)
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;
    use uuid::Uuid;

    use super::{
        BackupSyncMode, DestinationSession, DestinationType, TemporaryRcloneConfig,
        build_session_rclone_conf, delete_destination_session, destroy_session_rclone_conf,
        get_primary_destination, insert_destination_session, list_destination_sessions,
        update_destination_login,
    };
    use crate::storage::error::StorageError;
    use crate::storage::sqlcipher::SqlCipherMetadataStore;

    fn sample_session(id: &str, is_primary: bool) -> DestinationSession {
        DestinationSession {
            destination_id: id.to_owned(),
            label: format!("dest-{id}"),
            destination_type: DestinationType::Cloud,
            rclone_remote_name: format!("remote-{id}"),
            rclone_config_blob: format!("[remote-{id}]\ntype = s3\n"),
            bucket: "bucket".to_owned(),
            path_prefix: "vault".to_owned(),
            is_primary,
            backup_mode: Some(BackupSyncMode::Mirror),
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
        assert_eq!(sessions[0].backup_mode, Some(BackupSyncMode::Mirror));
    }

    #[tokio::test]
    async fn test_temporary_rclone_config_is_removed_when_dropped() {
        let config = TemporaryRcloneConfig::create().await.unwrap();
        let path = config.path();
        std::fs::write(&path, "[remote]\ntoken = secret\n").unwrap();
        drop(config);
        assert!(!path.exists());
        assert!(!path.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn test_update_destination_login_changes_only_that_login() {
        let (_directory, _db_path, store) = create_store().await;
        for session in [sample_session("one", true), sample_session("two", false)] {
            insert_destination_session(&store, &session).await.unwrap();
        }

        let mut session = sample_session("one", true);
        session.rclone_config_blob = "[from-setup]\ntype = drive\ntoken = new\n".to_owned();
        update_destination_login(&store, &session).await.unwrap();

        let sessions = list_destination_sessions(&store).await.unwrap();
        let blob = |id: &str| {
            let session = sessions.iter().find(|s| s.destination_id == id).unwrap();
            session.rclone_config_blob.clone()
        };
        assert_eq!(blob("one"), "[remote-one]\ntype = drive\ntoken = new\n");
        assert_eq!(blob("two"), "[remote-two]\ntype = s3\n");

        let missing = update_destination_login(&store, &sample_session("three", false)).await;
        assert!(matches!(missing, Err(StorageError::NotFound)));
    }

    #[tokio::test]
    async fn test_destination_session_type_and_backup_mode_tags_round_trip() {
        let (_directory, _db_path, store) = create_store().await;
        let mut session = sample_session("two", false);
        session.destination_type = DestinationType::LocalPath;
        session.backup_mode = Some(BackupSyncMode::Accumulating);
        insert_destination_session(&store, &session)
            .await
            .expect("insert should succeed");

        let sessions = list_destination_sessions(&store).await.unwrap();
        assert_eq!(sessions[0].destination_type, DestinationType::LocalPath);
        assert_eq!(sessions[0].backup_mode, Some(BackupSyncMode::Accumulating));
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
        for (rclone_config, expected) in [
            ("[a]\ntype = b2\n", "Backblaze B2"),
            ("[a]\nclient_id = x\ntype=drive\n", "Google Drive"),
            ("[a]\ntype = onedrive\n", "OneDrive"),
            ("[a]\ntype = s3\n", "Rclone (s3)"),
            ("[a]\ntype = \n", "Rclone"),
        ] {
            session.rclone_config_blob = rclone_config.to_owned();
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
            "SELECT rclone_config_blob FROM destination_sessions LIMIT 1",
            [],
            |row| row.get(0),
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_session_rclone_conf_build_and_destroy_round_trip() {
        let (directory, _db_path, store) = create_store().await;
        insert_destination_session(&store, &sample_session("one", true))
            .await
            .expect("insert should succeed");

        let config_path = directory.path().join("rclone-session.conf");
        build_session_rclone_conf(&store, &config_path)
            .await
            .expect("build should succeed");
        assert!(config_path.exists());

        destroy_session_rclone_conf(&config_path)
            .await
            .expect("destroy should succeed");
        assert!(!config_path.exists());
    }

    #[tokio::test]
    async fn test_destination_session_insert_rejects_multiple_stanzas() {
        let (_directory, _db_path, store) = create_store().await;
        let mut session = sample_session("one", true);
        session.rclone_config_blob = "[remote-one]\ntype = s3\n[other]\ntype = s3\n".to_owned();

        let result = insert_destination_session(&store, &session).await;
        assert!(matches!(result, Err(StorageError::ConstraintViolation(_))));
    }

    #[tokio::test]
    async fn test_destination_session_insert_rewrites_header_to_remote_name() {
        let (_directory, _db_path, store) = create_store().await;
        let mut session = sample_session("one", true);
        // Simulate frontend sending a provider-named header instead of the backend remote name.
        session.rclone_config_blob = "[amazon_s3]\ntype = s3\n".to_owned();

        insert_destination_session(&store, &session)
            .await
            .expect("insert should succeed with header rewrite");

        let sessions = list_destination_sessions(&store).await.unwrap();
        assert_eq!(sessions.len(), 1);
        // The stored blob header must be rewritten to the backend-assigned remote name.
        assert!(
            sessions[0].rclone_config_blob.starts_with("[remote-one]"),
            "expected blob header '[remote-one]', got: {}",
            sessions[0].rclone_config_blob
        );
    }

    #[tokio::test]
    async fn test_build_session_rclone_conf_normalises_persisted_stanza_header() {
        let (directory, _db_path, store) = create_store().await;
        // Directly insert a blob whose header doesn't match the remote name (simulates
        // a blob written by an older code path before normalisation was applied).
        store
            .insert_destination_session(
                "dest-legacy".to_owned(),
                "legacy".to_owned(),
                "cloud".to_owned(),
                "remote-legacy".to_owned(),
                "[old_provider_name]\ntype = s3\n".to_owned(),
                "bucket".to_owned(),
                "vault".to_owned(),
                false,
                None,
                None,
            )
            .await
            .expect("manual insert should succeed");

        let output = directory.path().join("session.conf");
        build_session_rclone_conf(&store, &output)
            .await
            .expect("build should succeed by normalising the stanza header");

        let conf = tokio::fs::read_to_string(&output).await.unwrap();
        assert!(
            conf.contains("[remote-legacy]"),
            "conf should contain normalised header '[remote-legacy]', got:\n{conf}"
        );
    }

    #[test]
    fn test_destination_session_debug_redacts_rclone_config_blob() {
        let session = sample_session("redact-test", true);
        let debug_str = format!("{session:?}");
        assert!(
            debug_str.contains("<redacted>"),
            "debug output must redact rclone_config_blob, got: {debug_str}"
        );
        assert!(
            !debug_str.contains("type = s3"),
            "debug output must not contain blob content, got: {debug_str}"
        );
    }
}
