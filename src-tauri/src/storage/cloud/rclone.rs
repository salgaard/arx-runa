//! Production rclone-backed cloud transport implementation.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::b2_versions::{self, B2Folder, delete_all_versions};
use super::destination_session::DestinationSessionPublic;
use super::rclone_subprocess::{run_rclone, run_rclone_into_file};
use super::remote_path::{
    compose_remote_root, validate_remote_name, validate_remote_path, validate_remote_prefix,
};
use super::storage_folder::StorageFolder;
use super::{CloudTransport, CloudTransportError, DestinationType, SyncConfig};
use async_trait::async_trait;
use serde::Deserialize;
use zeroize::Zeroizing;

/// Options for `rclone deletefile`. Each provider only looks at its own, so they can always be given.
///
/// B2 isn't here, because rclone can't do it there.
const DELETE_FOR_GOOD: [&str; 2] = ["--drive-use-trash=false", "--onedrive-hard-delete=true"];
/// Also given where they are the default, because a config that the user wrote can say something else.
const MOVE_TO_TRASH: [&str; 3] = [
    "--drive-use-trash=true",
    "--onedrive-hard-delete=false",
    "--b2-hard-delete=false",
];

/// Up to this many files, `look_up` asks for each one. On Google Drive that takes 17 seconds for 256. Above,
/// it lists the folder, which takes about a second for 1,000 files, also for those that nobody asked for.
const MOST_SINGLE_LOOKS: usize = 256;
/// How long that listing may take. Enough for a vault with a million blobs. If nothing arrives any more, rclone
/// gives up by itself after five minutes.
const LISTING_LIMIT: Duration = Duration::from_secs(30 * 60);

/// How often a limited download is started, as often as rclone does it for the others.
const LIMITED_DOWNLOAD_TRIES: usize = 3;

/// How long a sync or a password change waits for B2 to log in, and to remove old lists. The next sync does
/// the rest.
const B2_LISTS_LIMIT: Duration = Duration::from_secs(30);
/// How long a sync waits for B2 to remove deleted blobs. The next sync does the rest.
const B2_TRASH_LIMIT: Duration = Duration::from_secs(60);

/// Whether the provider says that this login has no right to delete for good. It may still use the trash, as
/// a content manager on a shared drive of Google.
fn is_refusal(error: &CloudTransportError) -> bool {
    match error {
        CloudTransportError::AuthenticationFailed => true,
        CloudTransportError::RcloneProcessFailed {
            stderr_sanitised, ..
        } => stderr_sanitised.contains("insufficientFilePermissions"),
        _ => false,
    }
}

/// Stops `work` with [`CloudTransportError::Timeout`] after `limit`.
async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, CloudTransportError>>,
) -> Result<T, CloudTransportError> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or(Err(CloudTransportError::Timeout))
}

#[async_trait]
trait RcloneRunner: Send + Sync {
    async fn run(
        &self,
        args: Vec<OsString>,
        timeout: Duration,
    ) -> Result<String, CloudTransportError>;

    /// See [`run_rclone_into_file`].
    async fn run_into_file(
        &self,
        args: Vec<OsString>,
        timeout: Duration,
        path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError>;
}

struct RealRclone {
    binary_path: PathBuf,
}

#[async_trait]
impl RcloneRunner for RealRclone {
    async fn run(
        &self,
        args: Vec<OsString>,
        timeout: Duration,
    ) -> Result<String, CloudTransportError> {
        run_rclone(&self.binary_path, args, timeout).await
    }

    async fn run_into_file(
        &self,
        args: Vec<OsString>,
        timeout: Duration,
        path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        run_rclone_into_file(&self.binary_path, args, timeout, path, largest_size).await
    }
}

/// Cloud transport implementation backed by the bundled `rclone` sidecar.
pub struct RcloneTransport {
    /// `None` for a download of a share, which isn't one of the vault's destinations.
    destination_id: Option<String>,
    session_config_path: PathBuf,
    remote_root: String,
    /// The `remote_name:bucket` path used for container-level operations (e.g., mkdir).
    /// Does not include the path prefix. Empty for share-download transports.
    bucket_root: String,
    sync_config: SyncConfig,
    runner: Arc<dyn RcloneRunner>,
    /// Provider-specific sharing config (e.g. Google Drive SA JSON).
    /// Loaded from the vault DB at session open time; never logged.
    sharing_config: Option<serde_json::Value>,
}

impl RcloneTransport {
    /// Creates a production transport using the real rclone subprocess runner.
    pub fn new(
        binary_path: PathBuf,
        session_config_path: PathBuf,
        destination: &DestinationSessionPublic,
        sync_config: SyncConfig,
    ) -> Result<Self, CloudTransportError> {
        let remote_root = build_remote_root(destination)?;
        Ok(Self {
            destination_id: Some(destination.destination_id.clone()),
            session_config_path,
            remote_root,
            bucket_root: format!("{}:{}", destination.rclone_remote_name, destination.bucket),
            sync_config,
            runner: Arc::new(RealRclone { binary_path }),
            sharing_config: None,
        })
    }

    /// Creates a transport for downloading a received share using embedded B2 credentials.
    ///
    /// `remote_root` must be the full rclone remote root string, e.g. `"arxshare-dl:bucket/prefix"`.
    pub(crate) fn new_for_share_download(
        binary_path: PathBuf,
        session_config_path: PathBuf,
        remote_root: String,
    ) -> Self {
        Self {
            destination_id: None,
            session_config_path,
            remote_root,
            bucket_root: String::new(),
            sync_config: SyncConfig::default(),
            runner: Arc::new(RealRclone { binary_path }),
            sharing_config: None,
        }
    }

    /// Attaches a provider-specific sharing configuration to this transport.
    ///
    /// For Google Drive remotes, `config` must be the parsed Service Account JSON object.
    /// This value is never logged; callers must zeroize the source string after calling.
    pub fn with_sharing_config(mut self, config: Option<serde_json::Value>) -> Self {
        self.sharing_config = config;
        self
    }

    #[cfg(test)]
    fn with_runner(
        session_config_path: PathBuf,
        destination: &DestinationSessionPublic,
        sync_config: SyncConfig,
        runner: Arc<dyn RcloneRunner>,
    ) -> Result<Self, CloudTransportError> {
        Ok(Self {
            destination_id: Some(destination.destination_id.clone()),
            session_config_path,
            remote_root: build_remote_root(destination)?,
            bucket_root: format!("{}:{}", destination.rclone_remote_name, destination.bucket),
            sync_config,
            runner,
            sharing_config: None,
        })
    }

    fn base_args(&self) -> Vec<OsString> {
        vec![
            OsString::from("--config"),
            self.session_config_path.as_os_str().to_os_string(),
            // Not only for bad connections. On B2, rclone looks up the newest version of a file and then
            // downloads that one. Another device can replace and remove it in between. Without another
            // try, a header would look as if the user had deleted it, and a sync could replace the vault.
            OsString::from("--retries"),
            OsString::from("3"),
        ]
    }

    fn remote_target(&self, remote_path: &str) -> String {
        format!(
            "{}/{}",
            self.remote_root,
            remote_path.trim_start_matches('/')
        )
    }

    /// Name of the remote in the rclone config.
    fn remote_name(&self) -> &str {
        self.remote_root
            .split_once(':')
            .map_or("", |(name, _)| name)
    }

    /// Splits the vault's folder into the bucket and the path in it, which can be empty. `None` if there
    /// is no bucket.
    fn bucket_and_folder(&self) -> Option<(&str, &str)> {
        let (_, path) = self.remote_root.split_once(':')?;
        let (bucket, folder) = path.split_once('/').unwrap_or((path, ""));
        (!bucket.is_empty()).then_some((bucket, folder))
    }

    /// Connects to the vault's folder with B2's own API, or returns `None` if the storage isn't
    /// Backblaze B2.
    async fn b2_folder(&self) -> Result<Option<B2Folder>, CloudTransportError> {
        let conf = Zeroizing::new(tokio::fs::read_to_string(&self.session_config_path).await?);
        let Some((key_id, app_key)) =
            crate::sharing::b2_api::parse_b2_api_keys_for_remote(&conf, self.remote_name())
        else {
            return Ok(None);
        };
        let app_key = Zeroizing::new(app_key);
        let (bucket, folder) = self.bucket_and_folder().ok_or_else(|| {
            CloudTransportError::Other("cannot extract bucket name from remote root".to_owned())
        })?;
        within(
            B2_LISTS_LIMIT,
            B2Folder::connect(&key_id, &app_key, bucket, folder),
        )
        .await
        .map(Some)
    }

    /// Deletes a file with rclone. `options` say whether it goes to the trash.
    async fn delete_with_rclone(
        &self,
        remote_path: &str,
        options: &[&str],
    ) -> Result<(), CloudTransportError> {
        let mut args = self.base_args();
        args.push(OsString::from("deletefile"));
        args.push(OsString::from(self.remote_target(remote_path)));
        args.push(OsString::from("--quiet"));
        args.extend(options.iter().map(OsString::from));

        tracing::debug!(remote_path = %remote_path, ?options, "rclone delete");
        self.runner
            .run(
                args,
                Duration::from_secs(self.sync_config.operation_timeout_seconds),
            )
            .await
            .map(|_| ())
    }
}

#[derive(Debug, Deserialize)]
struct LsJsonEntry {
    #[serde(rename = "Path")]
    path: String,
    /// `-1` if the provider can't tell it.
    #[serde(rename = "Size", default)]
    size: Option<i64>,
}

fn parse_lsjson(output: &str) -> Result<Vec<LsJsonEntry>, CloudTransportError> {
    serde_json::from_str(output)
        .map_err(|error| CloudTransportError::Other(format!("invalid lsjson output: {error}")))
}

impl RcloneTransport {
    /// Looks for the files whose paths are in the file `names`, see [`CloudTransport::look_up`].
    async fn look(
        &self,
        names: &Path,
        option: Option<&str>,
        limit: Duration,
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        let mut args = self.base_args();
        args.push(OsString::from("lsjson"));
        args.push(OsString::from(&self.remote_root));
        args.push(OsString::from("--files-from-raw"));
        args.push(names.as_os_str().to_os_string());
        args.extend(option.map(OsString::from));
        args.push(OsString::from("--recursive"));
        args.push(OsString::from("--files-only"));
        args.push(OsString::from("--no-mimetype"));
        args.push(OsString::from("--no-modtime"));
        let output = match self.runner.run(args, limit).await {
            // Only a listing says that: the folder itself is gone.
            Err(CloudTransportError::NotFound) => return Ok(HashMap::new()),
            result => result?,
        };
        let found = parse_lsjson(&output)?.into_iter().map(|entry| {
            let size = entry.size.and_then(|size| u64::try_from(size).ok());
            (entry.path, size)
        });
        Ok(found.collect())
    }

    /// Copies one file to or from the storage, and replaces what is there.
    async fn copy_file(
        &self,
        source: OsString,
        target: OsString,
    ) -> Result<(), CloudTransportError> {
        let mut args = self.base_args();
        args.push(OsString::from("copyto"));
        args.push(source);
        args.push(target);
        args.push(OsString::from("--quiet"));
        args.push(OsString::from("--no-traverse"));
        // Otherwise rclone skips a file that looks the same, without an error. A new list often has the size
        // of the old one, and some storages keep no times.
        args.push(OsString::from("--ignore-times"));
        self.runner
            .run(
                args,
                Duration::from_secs(self.sync_config.operation_timeout_seconds),
            )
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl CloudTransport for RcloneTransport {
    async fn upload_blob(
        &self,
        local_path: &Path,
        remote_path: &str,
    ) -> Result<(), CloudTransportError> {
        let target = self.remote_target(validate_remote_path(remote_path)?);
        tracing::debug!(remote_path = %remote_path, "rclone upload");
        self.copy_file(local_path.into(), target.into()).await
    }

    async fn download_blob(
        &self,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<(), CloudTransportError> {
        let source = self.remote_target(validate_remote_path(remote_path)?);
        tracing::debug!(remote_path = %remote_path, "rclone download");
        self.copy_file(source.into(), local_path.into()).await
    }

    /// rclone only reads the file here, and the app writes it. `copyto` writes whatever is in the cloud under
    /// this name, also a whole folder, and it reserves the space for a file before its own limits count.
    async fn download_blob_up_to(
        &self,
        remote_path: &str,
        local_path: &Path,
        largest_size: u64,
    ) -> Result<(), CloudTransportError> {
        let remote_path = validate_remote_path(remote_path)?;
        let args = vec![
            OsString::from("--config"),
            self.session_config_path.as_os_str().to_os_string(),
            // rclone would print a file that it starts again behind the part that it has printed already.
            OsString::from("--retries"),
            OsString::from("1"),
            OsString::from("cat"),
            OsString::from(self.remote_target(remote_path)),
            OsString::from("--quiet"),
            // Otherwise rclone lists the folder first, and the key in a share package from B2 may not do that.
            OsString::from("--no-traverse"),
        ];
        let timeout = Duration::from_secs(self.sync_config.operation_timeout_seconds);

        tracing::debug!(remote_path = %remote_path, largest_size, "rclone limited download");
        let mut tries_left = LIMITED_DOWNLOAD_TRIES;
        loop {
            tries_left -= 1;
            let result = self
                .runner
                .run_into_file(args.clone(), timeout, local_path, largest_size)
                .await;
            match result {
                Err(CloudTransportError::RcloneProcessFailed { .. }) if tries_left > 0 => {}
                result => return result,
            }
        }
    }

    async fn delete_for_good(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        let remote_path = validate_remote_path(remote_path)?;
        let (result, belongs_in_trash) = match self.b2_folder().await {
            // rclone only deletes the newest version on B2, also with `--b2-hard-delete`. The one before it
            // could be read again then.
            Ok(Some(folder)) => {
                let deletion = delete_all_versions(&folder, remote_path);
                let result = within(B2_LISTS_LIMIT, deletion).await;
                // The next sync also finds hidden lists, so it is always right to hide the file.
                let is_left = matches!(&result, Err(error) if !matches!(error, CloudTransportError::NotFound));
                (result, is_left)
            }
            Ok(None) => {
                let result = self.delete_with_rclone(remote_path, &DELETE_FOR_GOOD).await;
                // After any other error the file stays, so that the next sync finds it and can still
                // delete it for good. Nothing looks for it in the trash.
                let is_refused = result.as_ref().is_err_and(is_refusal);
                (result, is_refused)
            }
            Err(error) => {
                let is_refused = is_refusal(&error);
                (Err(error), is_refused)
            }
        };
        if belongs_in_trash && let Err(error) = self.move_to_trash(remote_path).await {
            tracing::debug!(%error, "the file can't be moved to the trash either");
        }
        result
    }

    async fn move_to_trash(&self, remote_path: &str) -> Result<(), CloudTransportError> {
        let remote_path = validate_remote_path(remote_path)?;
        self.delete_with_rclone(remote_path, &MOVE_TO_TRASH).await
    }

    async fn remove_old_lists(&self) -> Result<(), CloudTransportError> {
        match self.b2_folder().await? {
            Some(folder) => within(B2_LISTS_LIMIT, b2_versions::remove_old_lists(&folder)).await,
            None => Ok(()),
        }
    }

    async fn empty_trash(
        &self,
        start: Option<&str>,
    ) -> Result<Option<String>, CloudTransportError> {
        match self.b2_folder().await? {
            Some(folder) => b2_versions::empty_trash(&folder, start, B2_TRASH_LIMIT).await,
            None => Ok(None),
        }
    }

    async fn look_up(
        &self,
        remote_paths: &[String],
    ) -> Result<HashMap<String, Option<u64>>, CloudTransportError> {
        for remote_path in remote_paths {
            validate_remote_path(remote_path)?;
        }
        // In a file, because a command line has a limit. The names tell nothing, and the cloud has them too.
        let names = tempfile::NamedTempFile::new()?;
        tokio::fs::write(names.path(), remote_paths.join("\n")).await?;
        if remote_paths.len() <= MOST_SINGLE_LOOKS {
            let limit = Duration::from_secs(self.sync_config.operation_timeout_seconds);
            // Otherwise rclone lists the whole folder, which can have very many files.
            match self.look(names.path(), Some("--no-traverse"), limit).await {
                // Some providers can only find a file by listing its folder. Then one listing is quicker.
                Err(CloudTransportError::Timeout) => {}
                result => return result,
            }
        }
        self.look(names.path(), None, LISTING_LIMIT).await
    }

    async fn list_blobs(&self, remote_prefix: &str) -> Result<Vec<String>, CloudTransportError> {
        let remote_prefix = validate_remote_prefix(remote_prefix)?;
        let mut args = self.base_args();
        args.push(OsString::from("lsjson"));
        let root_with_prefix = if remote_prefix.is_empty() {
            self.remote_root.clone()
        } else {
            self.remote_target(remote_prefix)
        };
        args.push(OsString::from(root_with_prefix));
        args.push(OsString::from("--recursive"));
        args.push(OsString::from("--files-only"));
        args.push(OsString::from("--no-mimetype"));
        args.push(OsString::from("--no-modtime"));

        let output = self
            .runner
            .run(
                args,
                Duration::from_secs(self.sync_config.operation_timeout_seconds),
            )
            .await?;
        let mut parsed: Vec<String> = parse_lsjson(&output)?
            .into_iter()
            .map(|entry| {
                if remote_prefix.is_empty() || entry.path.starts_with(remote_prefix) {
                    entry.path
                } else {
                    format!(
                        "{}/{}",
                        remote_prefix.trim_end_matches('/'),
                        entry.path.trim_start_matches('/')
                    )
                }
            })
            .collect();
        parsed.sort_unstable();
        Ok(parsed)
    }

    fn destination_id(&self) -> Option<&str> {
        self.destination_id.as_deref()
    }

    async fn ensure_folder(&self, remote_prefix: &str) -> Result<(), CloudTransportError> {
        let remote_prefix = validate_remote_path(remote_prefix)?;
        let mut args = self.base_args();
        args.push(OsString::from("mkdir"));
        args.push(OsString::from(self.remote_target(remote_prefix)));
        tracing::debug!(remote_prefix = %remote_prefix, "rclone mkdir");
        self.runner
            .run(
                args,
                Duration::from_secs(self.sync_config.operation_timeout_seconds),
            )
            .await
            .map(|_| ())
    }

    async fn ensure_container(&self) -> Result<(), CloudTransportError> {
        let mut args = self.base_args();
        args.push(OsString::from("mkdir"));
        args.push(OsString::from(&self.bucket_root));
        match self
            .runner
            .run(
                args,
                Duration::from_secs(self.sync_config.operation_timeout_seconds),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(CloudTransportError::RcloneProcessFailed {
                ref stderr_sanitised,
                ..
            }) if stderr_sanitised.contains("already_exists")
                || stderr_sanitised
                    .to_ascii_lowercase()
                    .contains("bucket name is already in use") =>
            {
                Err(CloudTransportError::BucketNameTaken)
            }
            Err(e) => Err(e),
        }
    }

    /// Generates scoped credentials for a share recipient.
    ///
    /// For Backblaze B2 remotes: creates a time-limited scoped application key.
    /// For Google Drive remotes: grants the configured Service Account writer
    /// permission on the share folder and pre-creates the receipt placeholder
    /// blobs (so the quota-less SA can later overwrite them in place).
    /// Returns `SharingNotSupported` for other backends.
    async fn generate_share_credentials(
        &self,
        path_prefix: &str,
        ttl_seconds: u32,
    ) -> Result<Option<serde_json::Value>, CloudTransportError> {
        let conf = Zeroizing::new(
            tokio::fs::read_to_string(&self.session_config_path)
                .await
                .map_err(CloudTransportError::IoError)?,
        );

        let remote_name = self
            .remote_root
            .split_once(':')
            .map(|(name, _)| name)
            .unwrap_or("");

        // B2 path
        if let Some((master_key_id, master_app_key)) =
            crate::sharing::b2_api::parse_b2_api_keys_for_remote(&conf, remote_name)
        {
            return self
                .generate_b2_share_credentials(
                    path_prefix,
                    ttl_seconds,
                    &master_key_id,
                    &master_app_key,
                )
                .await;
        }

        // Google Drive path
        if let Some((client_id, client_secret, refresh_token, root_folder_id)) =
            crate::sharing::gdrive_api::parse_gdrive_oauth_from_conf(&conf, remote_name)
        {
            return self
                .generate_gdrive_share_credentials(
                    path_prefix,
                    ttl_seconds,
                    &client_id,
                    &client_secret,
                    &refresh_token,
                    root_folder_id.as_deref(),
                )
                .await;
        }

        // SAFETY: message is a static string literal — safe to forward to frontend via IpcError.
        Err(CloudTransportError::SharingNotSupported(format!(
            "Remote '{remote_name}' is not a supported sharing backend \
             (Backblaze B2 or Google Drive)."
        )))
    }
}

impl RcloneTransport {
    /// Pre-creates the owner-owned `receipts/` and `import-receipts/` placeholder
    /// blobs for a Google Drive share.
    ///
    /// Uploaded via the owner's own (quota-bearing) transport so the recipient's
    /// Service Account can later overwrite them in place. Best-effort: every
    /// failure is logged at `warn` and does not abort share creation.
    async fn precreate_gdrive_receipt_placeholders(&self, path_prefix: &str) {
        let base = path_prefix.trim_end_matches('/');
        let local = std::env::temp_dir().join(format!(
            "arx-rcpt-placeholder-{}.blob",
            uuid::Uuid::new_v4()
        ));
        if let Err(e) = tokio::fs::write(&local, crate::sharing::RECEIPT_PLACEHOLDER).await {
            tracing::warn!(%e, "receipt placeholder: temp write failed");
            return;
        }
        for dir in ["receipts", "import-receipts"] {
            let remote_path = format!("{base}/{dir}/{}", crate::sharing::RECEIPT_BLOB_NAME);
            if let Err(e) = self.upload_blob(&local, &remote_path).await {
                tracing::warn!(%e, dir, "receipt placeholder: pre-create failed");
            }
        }
        let _ = tokio::fs::remove_file(&local).await;
    }

    async fn generate_b2_share_credentials(
        &self,
        path_prefix: &str,
        ttl_seconds: u32,
        master_key_id: &str,
        master_app_key: &str,
    ) -> Result<Option<serde_json::Value>, CloudTransportError> {
        let bucket_name = self
            .remote_root
            .split_once(':')
            .and_then(|(_, rest)| rest.split('/').next())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CloudTransportError::Other("cannot extract bucket name from remote root".to_owned())
            })?
            .to_owned();

        let auth = crate::sharing::b2_api::b2_authorize_account(master_key_id, master_app_key)
            .await
            .map_err(|_| CloudTransportError::Other("B2 authorization failed".to_owned()))?;

        let client = reqwest::Client::new();
        let bucket_id = crate::sharing::b2_api::b2_get_bucket_id(&client, &auth, &bucket_name)
            .await
            .map_err(|e| {
                CloudTransportError::Other(format!(
                    "B2 bucket lookup failed for '{bucket_name}': {e}"
                ))
            })?;

        let capabilities = vec!["readFiles", "listBuckets", "writeFiles"];

        let app_key = crate::sharing::b2_api::b2_create_application_key(
            &client,
            &auth,
            &bucket_id,
            path_prefix,
            &capabilities,
            ttl_seconds,
        )
        .await
        .map_err(|e| {
            CloudTransportError::Other(format!(
                "B2 key creation failed (check that your key has writeKeys capability): {e}"
            ))
        })?;

        tracing::debug!(key_id = %app_key.application_key_id, "created B2 scoped key");

        let creds = serde_json::json!({
            "provider": "b2",
            "bucket": bucket_name,
            "download_url": auth.download_url,
            "key_id": app_key.application_key_id,
            "application_key": app_key.application_key,
            "path_prefix": path_prefix,
            "receipt_requested": true,
        });

        Ok(Some(creds))
    }

    async fn generate_gdrive_share_credentials(
        &self,
        path_prefix: &str,
        _ttl_seconds: u32,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
        root_folder_id: Option<&str>,
    ) -> Result<Option<serde_json::Value>, CloudTransportError> {
        use crate::sharing::gdrive_api;

        let sa_config = self.sharing_config.as_ref().ok_or_else(|| {
            // SAFETY: message is a static string literal — safe to forward to frontend via IpcError.
            CloudTransportError::SharingNotSupported(
                "Google Drive sharing requires a Service Account to be configured \
                 in vault settings (Destinations → Sharing Setup)."
                    .to_owned(),
            )
        })?;

        let sa_email = sa_config["client_email"]
            .as_str()
            .ok_or_else(|| {
                CloudTransportError::Other(
                    "Service Account JSON missing 'client_email' field".to_owned(),
                )
            })?
            .to_owned();

        let sa_json_str = Zeroizing::new(serde_json::to_string(sa_config).map_err(|e| {
            CloudTransportError::Other(format!("failed to serialise SA JSON: {e}"))
        })?);
        // Note: `sa_json_str` is subsequently moved into a `serde_json::Value` via `json!{}`.
        // `serde_json::Value` does not implement `Zeroize`, so the heap copy inside that value
        // is not covered by zeroing on drop. The `Zeroizing` wrapper above still ensures this
        // local binding is zeroed when it goes out of scope.

        let client = reqwest::Client::new();
        let token = if client_id.is_empty() {
            // No custom OAuth credentials stored (rclone built-in app); read the access token
            // that rclone wrote to the session config during the most recent sync operation.
            let conf = Zeroizing::new(
                tokio::fs::read_to_string(&self.session_config_path)
                    .await
                    .map_err(CloudTransportError::IoError)?,
            );
            let remote_name = self
                .remote_root
                .split_once(':')
                .map(|(n, _)| n)
                .unwrap_or("");
            let access_token = gdrive_api::parse_gdrive_access_token_from_conf(&conf, remote_name)
                .ok_or_else(|| {
                    CloudTransportError::Other(
                        "Drive access token not found in session config; \
                             sync the vault to refresh it."
                            .to_owned(),
                    )
                })?;
            gdrive_api::GdriveAccessToken { access_token }
        } else {
            gdrive_api::gdrive_refresh_token(&client, client_id, client_secret, refresh_token)
                .await
                .map_err(|e| {
                    CloudTransportError::Other(format!("Drive token refresh failed: {e}"))
                })?
        };

        // remote_root is "remote:dest_path_prefix" (e.g. "arx_20e5c4d0:arx-runa-new").
        // path_prefix is relative to that destination root (e.g. "shared/<id>/").
        // Drive folder resolution must walk the full path from root_folder_id (or Drive root).
        let dest_path = self
            .remote_root
            .split_once(':')
            .map(|(_, p)| p.trim_matches('/'))
            .unwrap_or("");
        let full_drive_path = if dest_path.is_empty() {
            path_prefix.to_owned()
        } else {
            format!("{}/{}", dest_path, path_prefix.trim_start_matches('/'))
        };

        let folder_id = gdrive_api::gdrive_resolve_folder_id(
            &client,
            &token.access_token,
            root_folder_id,
            &full_drive_path,
        )
        .await
        .map_err(|e| {
            CloudTransportError::Other(format!(
                "Drive folder lookup failed for '{full_drive_path}': {e}"
            ))
        })?;

        let permission = gdrive_api::gdrive_create_permission(
            &client,
            &token.access_token,
            &folder_id,
            &sa_email,
            // Google Drive rejects expirationTime on personal My Drive items; revocation
            // deletes the permission explicitly so a TTL is not required for correctness.
            None,
        )
        .await
        .map_err(|e| CloudTransportError::Other(format!("Drive permission grant failed: {e}")))?;

        tracing::debug!(permission_id = %permission.permission_id, "granted Google Drive SA permission");

        // Pre-create the owner-owned receipt blobs so the recipient SA (no Drive
        // storage quota) can update them in place instead of creating new files.
        // Best-effort: failure only disables receipts, not the share itself.
        self.precreate_gdrive_receipt_placeholders(path_prefix)
            .await;

        Ok(Some(serde_json::json!({
            "provider": "drive",
            "folder_id": folder_id,
            "sa_credentials_json": sa_json_str.as_str(),
            "path_prefix": path_prefix,
            "permission_id": permission.permission_id,
            // Mirrors B2: signals the recipient to upload delivery-receipt blobs. The
            // SA is granted writer access (see `gdrive_create_permission`) so it can.
            "receipt_requested": true,
        })))
    }
}

fn build_remote_root(
    destination: &DestinationSessionPublic,
) -> Result<String, CloudTransportError> {
    match destination.destination_type {
        DestinationType::LocalPath => {
            let folder = StorageFolder::parse(&destination.path_prefix)
                .map_err(|error| CloudTransportError::Other(error.to_string()))?;
            let remote_name = validate_remote_name(&destination.rclone_remote_name)?;
            Ok(format!("{remote_name}:{}", folder.for_rclone()))
        }
        DestinationType::Cloud => compose_remote_root(
            &destination.rclone_remote_name,
            &destination.bucket,
            &destination.path_prefix,
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::storage::cloud::{DestinationSessionPublic, DestinationType};
    use crate::tests::bundled_rclone::bundled_rclone;
    use tokio::sync::Mutex;

    #[derive(Default)]
    struct StubRclone {
        scripted: Mutex<VecDeque<Result<String, CloudTransportError>>>,
        /// The arguments of every call.
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl StubRclone {
        fn from(scripted: Vec<Result<String, CloudTransportError>>) -> Arc<Self> {
            Arc::new(Self {
                scripted: Mutex::new(VecDeque::from(scripted)),
                calls: Mutex::default(),
            })
        }
    }

    #[async_trait]
    impl RcloneRunner for StubRclone {
        async fn run(
            &self,
            args: Vec<OsString>,
            _timeout: Duration,
        ) -> Result<String, CloudTransportError> {
            let args = args.into_iter().map(|arg| arg.into_string().unwrap());
            self.calls.lock().await.push(args.collect());
            self.scripted
                .lock()
                .await
                .pop_front()
                .unwrap_or_else(|| Ok(String::new()))
        }

        async fn run_into_file(
            &self,
            args: Vec<OsString>,
            timeout: Duration,
            _path: &Path,
            _largest_size: u64,
        ) -> Result<(), CloudTransportError> {
            self.run(args, timeout).await.map(|_| ())
        }
    }

    fn destination() -> DestinationSessionPublic {
        DestinationSessionPublic {
            destination_id: "dest-1".to_owned(),
            label: "primary".to_owned(),
            destination_type: DestinationType::Cloud,
            rclone_remote_name: "remote".to_owned(),
            bucket: "bucket".to_owned(),
            path_prefix: "vault".to_owned(),
            is_primary: true,
        }
    }

    fn transport_with(scripted: Vec<Result<String, CloudTransportError>>) -> RcloneTransport {
        RcloneTransport::with_runner(
            PathBuf::from("session.conf"),
            &destination(),
            SyncConfig::default(),
            StubRclone::from(scripted),
        )
        .expect("destination should produce valid remote root")
    }

    #[tokio::test]
    async fn test_upload_blob_success() {
        let transport = transport_with(vec![Ok(String::new())]);
        let result = transport
            .upload_blob(Path::new("local.bin"), "vault-header.json")
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_download_blob_not_found_propagates() {
        let transport = transport_with(vec![Err(CloudTransportError::NotFound)]);
        let result = transport
            .download_blob("vault-header.json", Path::new("local.bin"))
            .await;
        assert!(matches!(result, Err(CloudTransportError::NotFound)));
    }

    #[tokio::test]
    async fn test_move_to_trash_timeout_propagates() {
        let transport = transport_with(vec![Err(CloudTransportError::Timeout)]);
        let result = transport.move_to_trash("vault/a.blob").await;
        assert!(matches!(result, Err(CloudTransportError::Timeout)));
    }

    /// The defaults of rclone are the other way round for some providers, and a config that the user
    /// wrote can change them.
    #[tokio::test]
    async fn test_both_ways_to_delete_tell_rclone_about_the_trash() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("session.conf");
        std::fs::write(&config, "[remote]\ntype = drive\n").unwrap();
        let rclone = StubRclone::from(Vec::new());
        let transport = RcloneTransport::with_runner(
            config,
            &destination(),
            SyncConfig::default(),
            rclone.clone(),
        )
        .unwrap();

        transport
            .delete_for_good("vault-header.json")
            .await
            .unwrap();
        transport.move_to_trash("vault/a.blob").await.unwrap();

        let calls = rclone.calls.lock().await;
        let [for_good, to_trash] = calls.as_slice() else {
            panic!("two calls expected: {calls:?}");
        };
        for option in ["--drive-use-trash=false", "--onedrive-hard-delete=true"] {
            assert!(for_good.iter().any(|arg| arg == option), "{for_good:?}");
        }
        for option in [
            "--drive-use-trash=true",
            "--onedrive-hard-delete=false",
            "--b2-hard-delete=false",
        ] {
            assert!(to_trash.iter().any(|arg| arg == option), "{to_trash:?}");
        }
    }

    /// B2 can stop answering just after a password change, and the lock waits for that change.
    #[tokio::test(start_paused = true)]
    async fn test_work_on_b2_stops_at_its_limit() {
        let never = std::future::pending::<Result<(), CloudTransportError>>();
        let result = within(B2_LISTS_LIMIT, never).await;
        assert!(matches!(result, Err(CloudTransportError::Timeout)));
        assert!(within(B2_LISTS_LIMIT, async { Ok(()) }).await.is_ok());
    }

    /// A login that may not delete for good must not leave an old list in the folder. But after a short
    /// problem the list must stay there, because nothing looks for it in the trash.
    #[tokio::test]
    async fn test_a_file_that_cannot_be_deleted_for_good_goes_to_the_trash() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("session.conf");
        std::fs::write(&config, "[remote]\ntype = drive\n").unwrap();
        let google_says = |reason: &str| CloudTransportError::RcloneProcessFailed {
            exit_code: 1,
            stderr_sanitised: format!("googleapi: Error 403: some text, {reason}"),
        };
        for (error, expected_calls) in [
            (google_says("insufficientFilePermissions"), 2),
            (CloudTransportError::AuthenticationFailed, 2),
            // The next sync can still delete it for good.
            (google_says("userRateLimitExceeded"), 1),
            (CloudTransportError::Timeout, 1),
            (CloudTransportError::NotFound, 1),
        ] {
            let expected_error = error.to_string();
            let rclone = StubRclone::from(vec![Err(error)]);
            let transport = RcloneTransport::with_runner(
                config.clone(),
                &destination(),
                SyncConfig::default(),
                rclone.clone(),
            )
            .unwrap();

            let result = transport.delete_for_good("manifest/list.blob").await;

            assert_eq!(result.unwrap_err().to_string(), expected_error);
            let calls = rclone.calls.lock().await;
            assert_eq!(calls.len(), expected_calls, "{expected_error}");
            if let Some(second) = calls.get(1) {
                assert!(second.iter().any(|arg| arg == "--drive-use-trash=true"));
            }
        }
    }

    /// See `base_args`: with one try, a file that another device replaces can look as if it were deleted.
    #[tokio::test]
    async fn test_downloads_are_tried_more_than_once() {
        let rclone = StubRclone::from(Vec::new());
        let transport = RcloneTransport::with_runner(
            PathBuf::from("session.conf"),
            &destination(),
            SyncConfig::default(),
            rclone.clone(),
        )
        .unwrap();

        transport
            .download_blob("vault-header.json", Path::new("local.bin"))
            .await
            .unwrap();

        let calls = rclone.calls.lock().await;
        assert!(calls[0].windows(2).any(|pair| pair == ["--retries", "3"]));
    }

    /// Verifies that a bad connection gets another try, and that other errors don't.
    #[tokio::test]
    async fn test_limited_download_is_tried_again_after_a_failure_of_rclone() {
        let failed = || {
            Err(CloudTransportError::RcloneProcessFailed {
                exit_code: 5,
                stderr_sanitised: String::new(),
            })
        };
        let works = || Ok(String::new());
        for (answers, expected_calls, expected_error) in [
            (vec![works()], 1, None),
            (vec![failed(), failed(), works()], 3, None),
            (
                vec![failed(), failed(), failed(), works()],
                3,
                Some("rclone process failed with exit code 5"),
            ),
            (
                vec![Err(CloudTransportError::TooLarge), works()],
                1,
                Some("the file in the cloud is larger than allowed"),
            ),
            (
                vec![Err(CloudTransportError::NotFound), works()],
                1,
                Some("blob not found at remote path"),
            ),
        ] {
            let rclone = StubRclone::from(answers);
            let transport = RcloneTransport::with_runner(
                PathBuf::from("session.conf"),
                &destination(),
                SyncConfig::default(),
                rclone.clone(),
            )
            .unwrap();

            let result = transport
                .download_blob_up_to("shared/a.blob", Path::new("local.bin"), 100)
                .await;

            let error = result.err().map(|error| error.to_string());
            assert_eq!(error.as_deref(), expected_error);
            let calls = rclone.calls.lock().await;
            assert_eq!(calls.len(), expected_calls);
            // The key in a share package from B2 may not list the folder.
            assert!(calls[0].iter().any(|arg| arg == "--no-traverse"));
        }
    }

    /// Runs the bundled rclone: whatever the other person puts in the cloud, at most one file of the allowed
    /// size arrives.
    #[tokio::test]
    async fn test_bundled_rclone_only_downloads_files_up_to_the_limit() {
        let rclone = bundled_rclone();
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        std::fs::create_dir_all(path("cloud/folder.blob/more")).unwrap();
        std::fs::create_dir(path("local")).unwrap();
        std::fs::write(path("rclone.conf"), "").unwrap();
        let transport = RcloneTransport::new_for_share_download(
            rclone,
            path("rclone.conf"),
            path("cloud").to_str().unwrap().to_owned(),
        );
        let local_path = path("local/fetched");

        // A receipt, and a chunk of the smallest and of the usual size.
        for limit in [4096, 131_072 + 40, 4_194_304 + 40] {
            for (size, is_allowed) in [
                (limit - 1, true),
                (limit, true),
                (limit + 1, false),
                (limit * 5, false),
            ] {
                let contents: Vec<u8> = (0..size).map(|index| (index / 7) as u8).collect();
                std::fs::write(path("cloud/a.blob"), &contents).unwrap();

                let result = transport
                    .download_blob_up_to("a.blob", &local_path, limit as u64)
                    .await;

                let what = format!("{size} bytes with a limit of {limit}: {result:?}");
                if is_allowed {
                    assert!(result.is_ok(), "{what}");
                    assert!(std::fs::read(&local_path).unwrap() == contents, "{what}");
                    std::fs::remove_file(&local_path).unwrap();
                } else {
                    assert!(
                        matches!(result, Err(CloudTransportError::TooLarge)),
                        "{what}"
                    );
                    assert!(!local_path.exists(), "{what}");
                }
            }
        }

        let missing = transport
            .download_blob_up_to("b.blob", &local_path, 100)
            .await;
        assert!(matches!(missing, Err(CloudTransportError::NotFound)));

        // A folder in the place of a file. Its files must not be copied.
        std::fs::write(path("cloud/folder.blob/one.exe"), "one").unwrap();
        std::fs::write(path("cloud/folder.blob/more/two.exe"), "two").unwrap();
        let _ = transport
            .download_blob_up_to("folder.blob", &local_path, 100)
            .await;
        assert!(!local_path.is_dir());
        assert!(std::fs::read_dir(path("local")).unwrap().count() <= 1);
    }

    #[test]
    fn test_bucket_and_folder_are_split_wherever_the_user_wrote_them() {
        for (bucket, path_prefix, expected) in [
            ("bucket", "folder/vault", Some(("bucket", "folder/vault"))),
            ("bucket", "", Some(("bucket", ""))),
            ("", "bucket/folder", Some(("bucket", "folder"))),
            ("", "", None),
        ] {
            let mut destination = destination();
            destination.bucket = bucket.to_owned();
            destination.path_prefix = path_prefix.to_owned();
            let transport = RcloneTransport::with_runner(
                PathBuf::from("session.conf"),
                &destination,
                SyncConfig::default(),
                StubRclone::from(Vec::new()),
            )
            .unwrap();
            assert_eq!(transport.bucket_and_folder(), expected);
        }
    }

    #[tokio::test]
    async fn test_list_blobs_parses_json_and_sorts() {
        let transport = transport_with(vec![Ok(
            r#"[{"Path":"vault/b.blob"},{"Path":"vault/a.blob"}]"#.to_owned(),
        )]);
        let result = transport.list_blobs("vault/").await.unwrap();
        assert_eq!(result, vec!["vault/a.blob", "vault/b.blob"]);
    }

    /// Verifies that a file without a known size is there, and that rclone doesn't read the whole folder.
    #[tokio::test]
    async fn test_look_up_returns_the_files_that_are_there() {
        let rclone = StubRclone::from(vec![
            Ok(
                r#"[{"Path":"vault/a.blob","Size":7},{"Path":"vault/b.blob","Size":-1}]"#
                    .to_owned(),
            ),
            Ok("[]".to_owned()),
            Err(CloudTransportError::Timeout),
            Ok(r#"[{"Path":"vault/a.blob","Size":7}]"#.to_owned()),
        ]);
        let transport = RcloneTransport::with_runner(
            PathBuf::from("session.conf"),
            &destination(),
            SyncConfig::default(),
            rclone.clone(),
        )
        .unwrap();
        let paths = ["vault/a.blob", "vault/b.blob", "vault/c.blob"].map(str::to_owned);

        let found = transport.look_up(&paths).await.unwrap();

        let expected = [(paths[0].clone(), Some(7)), (paths[1].clone(), None)];
        assert_eq!(found, HashMap::from(expected));
        let calls = rclone.calls.lock().await;
        assert!(calls[0].iter().any(|arg| arg == "--no-traverse"));

        drop(calls);

        let unsafe_path = ["../vault/a.blob".to_owned()];
        assert!(transport.look_up(&unsafe_path).await.is_err());
        let calls = rclone.calls.lock().await;
        assert_eq!(calls.len(), 1, "rclone must not see such a path");
        drop(calls);

        // One listing is much faster for so many.
        let many: Vec<String> = (0..=MOST_SINGLE_LOOKS)
            .map(|index| format!("vault/{index}.blob"))
            .collect();
        assert!(transport.look_up(&many).await.unwrap().is_empty());
        let calls = rclone.calls.lock().await;
        assert!(!calls[1].iter().any(|arg| arg == "--no-traverse"));
        drop(calls);

        // It is also quicker if the provider has to list the folder for each file.
        assert_eq!(transport.look_up(&paths[..1]).await.unwrap().len(), 1);
        let calls = rclone.calls.lock().await;
        assert!(calls[2].iter().any(|arg| arg == "--no-traverse"));
        assert!(!calls[3].iter().any(|arg| arg == "--no-traverse"));
    }

    #[tokio::test]
    async fn test_non_zero_rclone_failure_is_preserved() {
        let transport = transport_with(vec![Err(CloudTransportError::RcloneProcessFailed {
            exit_code: 7,
            stderr_sanitised: "failed".to_owned(),
        })]);
        let result = transport.move_to_trash("vault/a.blob").await;
        assert!(matches!(
            result,
            Err(CloudTransportError::RcloneProcessFailed { exit_code: 7, .. })
        ));
    }

    #[tokio::test]
    async fn test_authentication_failed_is_preserved() {
        let transport = transport_with(vec![Err(CloudTransportError::AuthenticationFailed)]);
        let result = transport
            .upload_blob(Path::new("local.bin"), "vault/a.blob")
            .await;
        assert!(matches!(
            result,
            Err(CloudTransportError::AuthenticationFailed)
        ));
    }

    #[tokio::test]
    async fn test_stubbed_round_trip_sequence_upload_list_download_delete() {
        let transport = transport_with(vec![
            Ok(String::new()),
            Ok(r#"[{"Path":"vault/header.json"}]"#.to_owned()),
            Ok(String::new()),
            Ok(String::new()),
        ]);

        transport
            .upload_blob(Path::new("header.bin"), "vault/header.json")
            .await
            .unwrap();
        let listed = transport.list_blobs("vault/").await.unwrap();
        assert_eq!(listed, vec!["vault/header.json"]);
        transport
            .download_blob("vault/header.json", Path::new("downloaded.bin"))
            .await
            .unwrap();
        transport.move_to_trash("vault/header.json").await.unwrap();
    }

    #[test]
    fn test_transport_creation_fails_closed_for_invalid_remote_root_components() {
        let mut invalid = destination();
        invalid.path_prefix = "/vault".to_owned();
        let result = RcloneTransport::with_runner(
            PathBuf::from("session.conf"),
            &invalid,
            SyncConfig::default(),
            StubRclone::from(vec![]),
        );
        assert!(matches!(result, Err(CloudTransportError::Other(_))));
    }

    #[test]
    fn test_transport_creation_fails_for_local_path_with_parent_traversal() {
        let mut invalid = destination();
        invalid.destination_type = DestinationType::LocalPath;
        invalid.path_prefix = "/home/user/../../etc/passwd".to_owned();
        let result = RcloneTransport::with_runner(
            PathBuf::from("session.conf"),
            &invalid,
            SyncConfig::default(),
            StubRclone::from(vec![]),
        );
        assert!(matches!(result, Err(CloudTransportError::Other(_))));
    }

    #[test]
    fn test_transport_creation_succeeds_for_a_folder() {
        let mut local = destination();
        local.destination_type = DestinationType::LocalPath;
        local.rclone_remote_name = "local-drive".to_owned();
        local.path_prefix = if cfg!(windows) {
            r"D:\vault\arx"
        } else {
            "/media/usb/arx"
        }
        .to_owned();
        let result = RcloneTransport::with_runner(
            PathBuf::from("session.conf"),
            &local,
            SyncConfig::default(),
            StubRclone::from(vec![]),
        );
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_ensure_container_bucket_name_taken_returns_bucket_name_taken_error() {
        let transport = transport_with(vec![Err(CloudTransportError::RcloneProcessFailed {
            exit_code: 1,
            stderr_sanitised: "b2 bucket already_exists".to_string(),
        })]);
        let result = transport.ensure_container().await;
        assert!(matches!(result, Err(CloudTransportError::BucketNameTaken)));
    }

    #[tokio::test]
    async fn test_ensure_container_success_returns_ok() {
        let transport = transport_with(vec![Ok(String::new())]);
        let result = transport.ensure_container().await;
        assert!(result.is_ok());
    }
}
