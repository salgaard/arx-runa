//! Google Drive REST API helpers for share credential generation and revocation.

use reqwest::Client;
use serde::Deserialize;
use thiserror::Error;

/// Errors produced by Google Drive API operations.
#[derive(Debug, Error)]
pub(crate) enum GdriveApiError {
    #[error("Google Drive API request failed")]
    Request(#[from] reqwest::Error),
    #[error("Google Drive API error (HTTP {status}): {body}")]
    Api { status: u16, body: String },
    #[error("token refresh failed: {0}")]
    TokenRefresh(String),
    #[error("folder not found for path prefix: {0}")]
    FolderNotFound(String),
}

/// A refreshed OAuth access token obtained from the token endpoint.
pub(crate) struct GdriveAccessToken {
    /// Short-lived bearer token for Drive API calls.
    pub access_token: String,
}

/// A Drive permission entry created by `gdrive_create_permission`.
pub(crate) struct GdrivePermission {
    /// Opaque permission ID returned by the Drive API (used for later deletion).
    pub permission_id: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct DriveFilesListResponse {
    files: Vec<DriveFile>,
}

#[derive(Deserialize)]
struct DriveFile {
    id: String,
}

#[derive(Deserialize)]
struct DrivePermissionResponse {
    id: String,
}

/// Exchanges a refresh token for a short-lived access token.
///
/// Calls `POST https://oauth2.googleapis.com/token`.
pub(crate) async fn gdrive_refresh_token(
    client: &Client,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<GdriveAccessToken, GdriveApiError> {
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect::<String>();
        return Err(GdriveApiError::TokenRefresh(format!(
            "HTTP {status}: {body}"
        )));
    }

    let data: TokenResponse = resp.json().await?;
    Ok(GdriveAccessToken {
        access_token: data.access_token,
    })
}

/// Resolves a rclone-style path prefix (e.g. `shared/<uuid>/`) to its Drive folder ID.
///
/// Walks the path components relative to `root_folder_id` (or `"root"` when absent),
/// querying Drive Files.list at each level.  Retries once after a 2-second delay if
/// the leaf folder is not found on the first attempt (handles Drive propagation lag
/// after a fresh rclone upload).
pub(crate) async fn gdrive_resolve_folder_id(
    client: &Client,
    access_token: &str,
    root_folder_id: Option<&str>,
    path_prefix: &str,
) -> Result<String, GdriveApiError> {
    let components: Vec<&str> = path_prefix.split('/').filter(|s| !s.is_empty()).collect();

    if components.is_empty() {
        return Err(GdriveApiError::FolderNotFound(path_prefix.to_owned()));
    }

    let mut parent_id = root_folder_id.unwrap_or("root").to_owned();

    for (depth, component) in components.iter().enumerate() {
        let is_leaf = depth == components.len() - 1;
        match find_drive_folder(client, access_token, &parent_id, component).await? {
            Some(id) => parent_id = id,
            None if is_leaf => {
                // One retry after short delay for Drive propagation lag.
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                match find_drive_folder(client, access_token, &parent_id, component).await? {
                    Some(id) => parent_id = id,
                    None => {
                        return Err(GdriveApiError::FolderNotFound(format!(
                            "{path_prefix} (component '{component}' not found under parent '{parent_id}')"
                        )));
                    }
                }
            }
            None => {
                return Err(GdriveApiError::FolderNotFound(format!(
                    "{path_prefix} (component '{component}' not found under parent '{parent_id}')"
                )));
            }
        }
    }

    Ok(parent_id)
}

async fn find_drive_folder(
    client: &Client,
    access_token: &str,
    parent_id: &str,
    name: &str,
) -> Result<Option<String>, GdriveApiError> {
    let q = format!(
        "'{parent_id}' in parents and name = '{name}' \
         and mimeType = 'application/vnd.google-apps.folder' and trashed = false"
    );
    let resp = client
        .get("https://www.googleapis.com/drive/v3/files")
        .bearer_auth(access_token)
        .query(&[
            ("q", q.as_str()),
            ("fields", "files(id,name)"),
            ("pageSize", "1"),
        ])
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect::<String>();
        return Err(GdriveApiError::Api { status, body });
    }

    let data: DriveFilesListResponse = resp.json().await?;
    Ok(data.files.into_iter().next().map(|f| f.id))
}

/// Grants a service account writer permission on a Drive folder with an optional expiry.
///
/// Writer (not reader) is required so the recipient can upload delivery-receipt blobs
/// back into the share folder, matching the B2 scoped key's `writeFiles` capability.
///
/// Calls `POST /drive/v3/files/{folder_id}/permissions`.
/// `expiration_rfc3339` must be an RFC 3339 string with millisecond precision
/// (e.g. `"2025-08-12T12:00:00.000Z"`) or `None` for no expiry.
pub(crate) async fn gdrive_create_permission(
    client: &Client,
    access_token: &str,
    folder_id: &str,
    sa_email: &str,
    expiration_rfc3339: Option<&str>,
) -> Result<GdrivePermission, GdriveApiError> {
    let mut body = serde_json::json!({
        "type": "user",
        // "writer" (not "reader") so the recipient SA can upload delivery-receipt
        // blobs back into the share folder. Mirrors the B2 scoped key, which is
        // granted `writeFiles` over the same share prefix.
        "role": "writer",
        "emailAddress": sa_email,
    });
    if let Some(expiry) = expiration_rfc3339 {
        body["expirationTime"] = serde_json::json!(expiry);
    }

    let url = format!("https://www.googleapis.com/drive/v3/files/{folder_id}/permissions");
    let resp = client
        .post(&url)
        .bearer_auth(access_token)
        .query(&[
            ("sendNotificationEmail", "false"),
            ("supportsAllDrives", "true"),
            ("fields", "id"),
        ])
        .json(&body)
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(400)
            .collect::<String>();
        return Err(GdriveApiError::Api { status, body });
    }

    let data: DrivePermissionResponse = resp.json().await?;
    Ok(GdrivePermission {
        permission_id: data.id,
    })
}

/// Revokes a Drive permission by deleting it.
///
/// Calls `DELETE /drive/v3/files/{folder_id}/permissions/{permission_id}`.
pub(crate) async fn gdrive_delete_permission(
    client: &Client,
    access_token: &str,
    folder_id: &str,
    permission_id: &str,
) -> Result<(), GdriveApiError> {
    let url = format!(
        "https://www.googleapis.com/drive/v3/files/{folder_id}/permissions/{permission_id}"
    );
    let resp = client
        .delete(&url)
        .bearer_auth(access_token)
        .query(&[("supportsAllDrives", "true")])
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect::<String>();
        return Err(GdriveApiError::Api { status, body });
    }

    Ok(())
}
