//! Backblaze B2 API helpers, for what rclone can't do: application keys for shares, and old versions of
//! files.

use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use thiserror::Error;

/// Errors produced by B2 API operations.
#[derive(Debug, Error)]
pub(crate) enum B2ApiError {
    #[error("B2 API request failed")]
    Request(#[from] reqwest::Error),
    #[error("B2 API error: {0}")]
    Api(String),
    /// B2 asks to send the same request again later.
    #[error("B2 is busy: {message}")]
    Busy {
        message: String,
        /// How long to wait, if B2 says so.
        wait: Option<Duration>,
    },
}

/// Credentials returned by `b2_authorize_account`.
pub(crate) struct B2Auth {
    /// The B2 account identifier.
    pub account_id: String,
    /// The API URL for subsequent B2 API calls.
    pub api_url: String,
    /// The download URL for reading objects from the bucket.
    pub download_url: String,
    /// The authorization token for subsequent B2 API calls.
    pub authorization_token: String,
}

/// Application key returned by `b2_create_application_key`.
pub(crate) struct B2AppKey {
    /// The identifier for the created application key (safe to log).
    pub application_key_id: String,
    /// The secret application key value (never log).
    pub application_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2AuthorizeResponse {
    account_id: String,
    api_info: B2ApiInfo,
    authorization_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2ApiInfo {
    storage_api: B2StorageApi,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2StorageApi {
    api_url: String,
    download_url: String,
}

/// Authenticates with B2 using the master key ID and application key.
pub(crate) async fn b2_authorize_account(
    key_id: &str,
    app_key: &str,
) -> Result<B2Auth, B2ApiError> {
    let client = Client::new();
    let resp = client
        .get("https://api.backblazeb2.com/b2api/v3/b2_authorize_account")
        .basic_auth(key_id, Some(app_key))
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(B2ApiError::Api("authorization failed".to_owned()));
    }

    let data: B2AuthorizeResponse = resp.json().await?;
    Ok(B2Auth {
        account_id: data.account_id,
        api_url: data.api_info.storage_api.api_url,
        download_url: data.api_info.storage_api.download_url,
        authorization_token: data.authorization_token,
    })
}

/// A login with version 4 of the API, which also says what the key may do.
pub(crate) struct B2Login {
    pub auth: B2Auth,
    /// The buckets that the key is limited to. Empty if it isn't limited.
    pub buckets: Vec<B2AllowedBucket>,
    /// The rights of the key, such as `"deleteFiles"`.
    pub capabilities: Vec<String>,
}

/// A bucket that a key is limited to.
#[derive(Deserialize)]
pub(crate) struct B2AllowedBucket {
    pub id: String,
    /// `None` if the bucket doesn't exist any more.
    pub name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2LoginResponse {
    account_id: String,
    api_info: B2LoginApiInfo,
    authorization_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2LoginApiInfo {
    storage_api: B2LoginStorageApi,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2LoginStorageApi {
    api_url: String,
    download_url: String,
    allowed: B2Allowed,
}

#[derive(Deserialize)]
struct B2Allowed {
    buckets: Option<Vec<B2AllowedBucket>>,
    capabilities: Vec<String>,
}

/// Like [`b2_authorize_account`], but also works with a key that is limited to several buckets. Older
/// versions of this call refuse such a key.
///
/// rclone logs in like this too. The other calls accept the login in every version.
pub(crate) async fn b2_authorize_account_v4(
    client: &Client,
    key_id: &str,
    app_key: &str,
) -> Result<B2Login, B2ApiError> {
    let resp = client
        .get("https://api.backblazeb2.com/b2api/v4/b2_authorize_account")
        .basic_auth(key_id, Some(app_key))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(error_from("b2_authorize_account", resp).await);
    }
    let data: B2LoginResponse = resp.json().await?;
    let storage_api = data.api_info.storage_api;
    Ok(B2Login {
        auth: B2Auth {
            account_id: data.account_id,
            api_url: storage_api.api_url,
            download_url: storage_api.download_url,
            authorization_token: data.authorization_token,
        },
        buckets: storage_api.allowed.buckets.unwrap_or_default(),
        capabilities: storage_api.allowed.capabilities,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2BucketListResponse {
    buckets: Vec<B2Bucket>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2Bucket {
    bucket_id: String,
    bucket_name: String,
}

/// Returns the bucket ID for a given bucket name.
pub(crate) async fn b2_get_bucket_id(
    client: &Client,
    auth: &B2Auth,
    bucket_name: &str,
) -> Result<String, B2ApiError> {
    let url = format!("{}/b2api/v3/b2_list_buckets", auth.api_url);
    let resp = client
        .post(&url)
        .header("Authorization", &auth.authorization_token)
        .json(&serde_json::json!({
            "accountId": auth.account_id,
            "bucketName": bucket_name,
        }))
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(error_from("b2_list_buckets", resp).await);
    }

    let data: B2BucketListResponse = resp.json().await?;
    data.buckets
        .into_iter()
        .find(|b| b.bucket_name == bucket_name)
        .map(|b| b.bucket_id)
        .ok_or_else(|| B2ApiError::Api(format!("bucket '{bucket_name}' not found in account")))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2CreateKeyResponse {
    application_key_id: String,
    application_key: String,
}

/// Creates a scoped B2 application key with the given capabilities and prefix.
///
/// `capabilities` should be `["readFiles", "listBuckets"]` at minimum.
/// Add `"writeFiles"` when receipt upload is required.
pub(crate) async fn b2_create_application_key(
    client: &Client,
    auth: &B2Auth,
    bucket_id: &str,
    name_prefix: &str,
    capabilities: &[&str],
    valid_duration_seconds: u32,
) -> Result<B2AppKey, B2ApiError> {
    let url = format!("{}/b2api/v3/b2_create_key", auth.api_url);
    // B2 keyName may only contain letters, digits, and dashes — strip slashes from path prefix.
    let safe_suffix: String = name_prefix
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(16)
        .collect();
    let resp = client
        .post(&url)
        .header("Authorization", &auth.authorization_token)
        .json(&serde_json::json!({
            "accountId": auth.account_id,
            "capabilities": capabilities,
            "keyName": format!("arx-share-{}", safe_suffix),
            "validDurationInSeconds": valid_duration_seconds,
            "bucketId": bucket_id,
            "namePrefix": name_prefix,
        }))
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(B2ApiError::Api(format!(
            "key creation failed ({}): {}",
            status, body
        )));
    }

    let data: B2CreateKeyResponse = resp.json().await?;
    Ok(B2AppKey {
        application_key_id: data.application_key_id,
        application_key: data.application_key,
    })
}

/// Deletes a B2 application key by key ID. Best-effort — errors are logged, not returned.
pub(crate) async fn b2_delete_key(
    client: &Client,
    auth: &B2Auth,
    application_key_id: &str,
) -> Result<(), B2ApiError> {
    let url = format!("{}/b2api/v3/b2_delete_key", auth.api_url);
    let resp = client
        .post(&url)
        .header("Authorization", &auth.authorization_token)
        .json(&serde_json::json!({ "applicationKeyId": application_key_id }))
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(B2ApiError::Api("key deletion failed".to_owned()));
    }
    Ok(())
}

/// One entry from `b2_list_file_versions`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct B2FileVersion {
    /// What B2 did when it made this version, such as `"upload"` or `"hide"`.
    pub action: String,
    /// `None` for a folder, which has no versions.
    pub file_id: Option<String>,
    /// Full name in the bucket.
    pub file_name: String,
    /// When the version was made, by B2's clock, in milliseconds since 1970.
    pub upload_timestamp: i64,
}

/// Where the next page of `b2_list_file_versions` starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct B2ListPosition {
    pub file_name: String,
    pub file_id: Option<String>,
}

/// One page of `b2_list_file_versions`.
pub(crate) struct B2FileVersionPage {
    /// Sorted by name, and the versions of one file from new to old.
    pub versions: Vec<B2FileVersion>,
    /// `None` on the last page.
    pub next: Option<B2ListPosition>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct B2ListFileVersionsResponse {
    files: Vec<B2FileVersion>,
    next_file_name: Option<String>,
    next_file_id: Option<String>,
}

/// Lists all versions of the files whose full name starts with `prefix`, also those that are hidden.
pub(crate) async fn b2_list_file_versions(
    client: &Client,
    auth: &B2Auth,
    bucket_id: &str,
    prefix: &str,
    start: Option<&B2ListPosition>,
) -> Result<B2FileVersionPage, B2ApiError> {
    /// B2 allows ten times as many, for the same price. But emptying the trash goes on from the last page
    /// that it finished, so deleting a whole page must fit in its time limit.
    const VERSIONS_PER_PAGE: u32 = 1_000;

    let mut body = serde_json::json!({
        "bucketId": bucket_id,
        "prefix": prefix,
        "maxFileCount": VERSIONS_PER_PAGE,
    });
    if let Some(start) = start {
        body["startFileName"] = start.file_name.as_str().into();
        if let Some(file_id) = &start.file_id {
            body["startFileId"] = file_id.as_str().into();
        }
    }
    let resp = client
        .post(format!("{}/b2api/v3/b2_list_file_versions", auth.api_url))
        .header("Authorization", &auth.authorization_token)
        .json(&body)
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(error_from("b2_list_file_versions", resp).await);
    }
    let data: B2ListFileVersionsResponse = resp.json().await?;
    Ok(B2FileVersionPage {
        versions: data.files,
        next: data.next_file_name.map(|file_name| B2ListPosition {
            file_name,
            file_id: data.next_file_id,
        }),
    })
}

/// Deletes one version of a file for good. If it is the newest one, the version before it can be read
/// again.
///
/// A version that is already gone is not an error, because another device can have been faster.
pub(crate) async fn b2_delete_file_version(
    client: &Client,
    auth: &B2Auth,
    file_name: &str,
    file_id: &str,
) -> Result<(), B2ApiError> {
    let resp = client
        .post(format!("{}/b2api/v3/b2_delete_file_version", auth.api_url))
        .header("Authorization", &auth.authorization_token)
        .json(&serde_json::json!({ "fileName": file_name, "fileId": file_id }))
        .send()
        .await?;
    if resp.status().is_success() {
        return Ok(());
    }
    match error_from("b2_delete_file_version", resp).await {
        B2ApiError::Api(message) if message.contains("file_not_present") => Ok(()),
        error => Err(error),
    }
}

/// Makes an error from an answer of B2, with the start of its text.
async fn error_from(call: &str, resp: reqwest::Response) -> B2ApiError {
    let status = resp.status();
    let wait = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|seconds| seconds.to_str().ok()?.parse().ok())
        .map(Duration::from_secs);
    let body = resp.text().await.unwrap_or_default();
    let body = body.chars().take(200).collect::<String>();
    let message = format!("{call} returned HTTP {}: {body}", status.as_u16());
    let is_busy = status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error();
    if is_busy {
        B2ApiError::Busy { message, wait }
    } else {
        B2ApiError::Api(message)
    }
}
