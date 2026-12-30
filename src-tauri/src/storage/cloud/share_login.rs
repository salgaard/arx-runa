//! Makes and removes the login that the receiver of a share gets for the shared folder.

use std::time::Duration;

use zeroize::Zeroizing;

use super::login::Login;
use super::rclone::RcloneTransport;
use super::{CloudTransport, CloudTransportError};
use crate::sharing::{b2_api, gdrive_api};

/// How long making or removing the login of a share may take. The clouds normally need a few seconds.
const SHARE_LOGIN_LIMIT: Duration = Duration::from_secs(2 * 60);

/// Returns the ID and the secret of the key for Backblaze B2, or `None` for another storage.
pub(super) fn b2_key(login: &Login) -> Option<(&str, &str)> {
    (login.storage_type() == "b2").then_some(())?;
    Some((login.get("account")?, login.get("key")?))
}

impl RcloneTransport {
    /// Generates scoped credentials for a share recipient.
    ///
    /// For Backblaze B2 remotes: creates a time-limited scoped application key.
    /// For Google Drive remotes: grants the configured Service Account writer
    /// permission on the share folder and pre-creates the receipt placeholder
    /// blobs (so the quota-less SA can later overwrite them in place).
    /// Returns `SharingNotSupported` for other backends.
    pub(super) async fn make_share_login(
        &self,
        path_prefix: &str,
        ttl_seconds: u32,
    ) -> Result<serde_json::Value, CloudTransportError> {
        let login = self.connection.login()?;
        if let Some((key_id, app_key)) = b2_key(&login) {
            let share_login = self.make_b2_share_login(path_prefix, ttl_seconds, key_id, app_key);
            return self.with_its_api(SHARE_LOGIN_LIMIT, share_login).await;
        }
        let storage_type = login.storage_type();
        if storage_type == "drive" {
            let share_login = self.make_gdrive_share_login(path_prefix);
            let share_login = self.with_its_api(SHARE_LOGIN_LIMIT, share_login).await?;
            // The share works without receipts, so it doesn't matter if this takes too long.
            let placeholders = self.precreate_gdrive_receipt_placeholders(path_prefix);
            let _ = tokio::time::timeout(SHARE_LOGIN_LIMIT, placeholders).await;
            return Ok(share_login);
        }
        // rclone's name for the storage has no secrets in it, so it can be shown to the user.
        Err(CloudTransportError::SharingNotSupported(format!(
            "Remote '{storage_type}' is not a supported sharing backend \
             (Backblaze B2 or Google Drive)."
        )))
    }

    /// Removes the login that a receiver has got: the permission `login_id` for the folder `folder_id` on Google
    /// Drive, or the key `login_id` on Backblaze B2, which has no `folder_id`.
    ///
    /// # Errors
    /// Also if this is the connection to another storage than the one with the share.
    pub(crate) async fn remove_share_login(
        &self,
        login_id: &str,
        folder_id: Option<&str>,
    ) -> Result<(), CloudTransportError> {
        let removal = self.remove_share_login_with_its_api(login_id, folder_id);
        self.with_its_api(SHARE_LOGIN_LIMIT, removal).await
    }

    async fn remove_share_login_with_its_api(
        &self,
        login_id: &str,
        folder_id: Option<&str>,
    ) -> Result<(), CloudTransportError> {
        let client = reqwest::Client::new();
        if let Some(folder_id) = folder_id {
            let access_token = self.google_access_token(&client).await?;
            return gdrive_api::gdrive_delete_permission(
                &client,
                &access_token,
                folder_id,
                login_id,
            )
            .await
            .map_err(|error| CloudTransportError::Other(error.to_string()));
        }
        let login = self.connection.login()?;
        let (key_id, app_key) = b2_key(&login)
            .ok_or_else(|| CloudTransportError::Other("this isn't Backblaze B2".to_owned()))?;
        let auth = b2_api::b2_authorize_account(key_id, app_key)
            .await
            .map_err(|error| CloudTransportError::Other(error.to_string()))?;
        b2_api::b2_delete_key(&client, &auth, login_id)
            .await
            .map_err(|error| CloudTransportError::Other(error.to_string()))
    }

    /// Returns a token that Google accepts now.
    async fn google_access_token(
        &self,
        client: &reqwest::Client,
    ) -> Result<Zeroizing<String>, CloudTransportError> {
        let login = self.connection.login()?;
        let token = login.get("token").unwrap_or_default();
        if login.storage_type() != "drive" {
            return Err(CloudTransportError::Other(
                "this isn't Google Drive".to_owned(),
            ));
        }
        let Some(client_id) = login.get("client_id") else {
            // Only rclone knows the secret of the client ID that all its users share, so it must renew the token.
            self.list_blobs(crate::storage::cloud::key_upload::MANIFEST_FOLDER)
                .await
                .map(drop)
                .or_else(|error| match error {
                    CloudTransportError::NotFound => Ok(()),
                    error => Err(error),
                })?;
            let renewed = |rclone: std::sync::Arc<super::running_rclone::RunningRclone>| async move {
                rclone.login_setting("token").await
            };
            let token = self.connection.run(renewed).await?.unwrap_or_default();
            return part_of_token(&token, "access_token").ok_or_else(|| {
                CloudTransportError::Other("the login has no access token".to_owned())
            });
        };
        let refresh_token = part_of_token(token, "refresh_token").ok_or_else(|| {
            CloudTransportError::Other("the login has no refresh token".to_owned())
        })?;
        let client_secret = login.get("client_secret").unwrap_or_default();
        gdrive_api::gdrive_refresh_token(client, client_id, client_secret, &refresh_token)
            .await
            .map(|token| Zeroizing::new(token.access_token))
            .map_err(|error| {
                CloudTransportError::Other(format!("Drive token refresh failed: {error}"))
            })
    }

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

    async fn make_b2_share_login(
        &self,
        path_prefix: &str,
        ttl_seconds: u32,
        master_key_id: &str,
        master_app_key: &str,
    ) -> Result<serde_json::Value, CloudTransportError> {
        let (bucket_name, _) = self
            .bucket_and_folder()
            .ok_or_else(|| CloudTransportError::Other("the storage has no bucket".to_owned()))?;

        let auth = b2_api::b2_authorize_account(master_key_id, master_app_key)
            .await
            .map_err(|_| CloudTransportError::Other("B2 authorization failed".to_owned()))?;

        let client = reqwest::Client::new();
        let bucket_id = b2_api::b2_get_bucket_id(&client, &auth, bucket_name)
            .await
            .map_err(|e| {
                CloudTransportError::Other(format!(
                    "B2 bucket lookup failed for '{bucket_name}': {e}"
                ))
            })?;

        let capabilities = vec!["readFiles", "listBuckets", "writeFiles"];

        let app_key = b2_api::b2_create_application_key(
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

        Ok(creds)
    }

    async fn make_gdrive_share_login(
        &self,
        path_prefix: &str,
    ) -> Result<serde_json::Value, CloudTransportError> {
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
        let access_token = self.google_access_token(&client).await?;

        // `path_prefix` starts at the vault's own folder, and Google wants the way from the top folder.
        let vault_folder = self.connection.folder().trim_matches('/');
        let full_drive_path = if vault_folder.is_empty() {
            path_prefix.to_owned()
        } else {
            format!("{}/{}", vault_folder, path_prefix.trim_start_matches('/'))
        };

        let folder_id = gdrive_api::gdrive_resolve_folder_id(
            &client,
            &access_token,
            self.connection.login()?.get("root_folder_id"),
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
            &access_token,
            &folder_id,
            &sa_email,
            // Google Drive rejects expirationTime on personal My Drive items; revocation
            // deletes the permission explicitly so a TTL is not required for correctness.
            None,
        )
        .await
        .map_err(|e| CloudTransportError::Other(format!("Drive permission grant failed: {e}")))?;

        tracing::debug!(permission_id = %permission.permission_id, "granted Google Drive SA permission");

        Ok(serde_json::json!({
            "provider": "drive",
            "folder_id": folder_id,
            "sa_credentials_json": sa_json_str.as_str(),
            "path_prefix": path_prefix,
            "permission_id": permission.permission_id,
            // Mirrors B2: signals the recipient to upload delivery-receipt blobs. The
            // SA is granted writer access (see `gdrive_create_permission`) so it can.
            "receipt_requested": true,
        }))
    }
}

/// Returns a part of the JSON in rclone's setting `token`.
fn part_of_token(token: &str, name: &str) -> Option<Zeroizing<String>> {
    let token: serde_json::Value = serde_json::from_str(token).ok()?;
    let part = token.get(name)?.as_str()?;
    (!part.is_empty()).then(|| Zeroizing::new(part.to_owned()))
}
