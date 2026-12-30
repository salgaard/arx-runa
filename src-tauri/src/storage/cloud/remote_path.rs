//! Remote path validation for rclone cloud operations.
//!
//! Anchored to `design.md#remote-path-sanitisation`.

use std::sync::OnceLock;

use regex::Regex;

use super::CloudTransportError;

const REMOTE_PATH_REGEX: &str = r"^[a-zA-Z0-9._/-]+$";

fn allowlist_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(REMOTE_PATH_REGEX).expect("remote path regex must compile"))
}

/// Validates a cloud-relative path used for upload/download/delete/list operations.
pub fn validate_remote_path(remote_path: &str) -> Result<&str, CloudTransportError> {
    if remote_path.is_empty() {
        return Err(CloudTransportError::Other(
            "remote path rejected: path is empty".to_owned(),
        ));
    }
    if remote_path.starts_with('/') {
        return Err(CloudTransportError::Other(
            "remote path rejected: absolute paths are not allowed".to_owned(),
        ));
    }
    if remote_path.contains("..") {
        return Err(CloudTransportError::Other(
            "remote path rejected: parent traversal is not allowed".to_owned(),
        ));
    }
    if remote_path.chars().any(char::is_control) {
        return Err(CloudTransportError::Other(
            "remote path rejected: control characters are not allowed".to_owned(),
        ));
    }
    if !allowlist_regex().is_match(remote_path) {
        return Err(CloudTransportError::Other(
            "remote path rejected: only [a-zA-Z0-9._/-] is allowed".to_owned(),
        ));
    }
    Ok(remote_path)
}

/// Validates a remote prefix. Empty prefix is accepted for list-all operations.
pub fn validate_remote_prefix(remote_prefix: &str) -> Result<&str, CloudTransportError> {
    if remote_prefix.is_empty() {
        return Ok(remote_prefix);
    }
    validate_remote_path(remote_prefix)
}

/// Checks the bucket and the folder of a vault, and returns the path of that folder in the storage. Both can be
/// empty.
pub(crate) fn compose_storage_path(
    bucket: &str,
    path_prefix: &str,
) -> Result<String, CloudTransportError> {
    let bucket = validate_remote_root_component("bucket", bucket, true)?;
    let path_prefix = validate_remote_root_component("path_prefix", path_prefix, true)?;
    let parts = [bucket, path_prefix].into_iter();
    let parts: Vec<&str> = parts.filter(|part| !part.is_empty()).collect();
    Ok(parts.join("/"))
}

pub(crate) fn validate_remote_root_component<'a>(
    label: &str,
    value: &'a str,
    allow_empty: bool,
) -> Result<&'a str, CloudTransportError> {
    if value.is_empty() && allow_empty {
        return Ok(value);
    }
    if value.is_empty() {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} is empty"
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} contains control characters"
        )));
    }
    if value.starts_with('/') || value.ends_with('/') {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} must not start or end with '/'"
        )));
    }
    if value.contains("//") {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} must not contain empty path segments"
        )));
    }
    if value.contains("..") {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} must not contain parent traversal"
        )));
    }
    if value.contains(':') {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} must not contain ':'"
        )));
    }
    if value.contains('\\') {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} must not contain '\\\\'"
        )));
    }
    if !allowlist_regex().is_match(value) {
        return Err(CloudTransportError::Other(format!(
            "remote root rejected: {label} contains disallowed characters"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::{compose_storage_path, validate_remote_path, validate_remote_prefix};
    use crate::storage::cloud::CloudTransportError;

    #[test]
    fn test_validate_remote_path_accepts_common_safe_paths() {
        assert_eq!(
            validate_remote_path("vault-header.json").unwrap(),
            "vault-header.json"
        );
        assert_eq!(
            validate_remote_path("vault/uuid.blob").unwrap(),
            "vault/uuid.blob"
        );
    }

    #[test]
    fn test_validate_remote_path_rejects_parent_traversal() {
        let result = validate_remote_path("../escape");
        assert!(matches!(result, Err(CloudTransportError::Other(_))));
    }

    #[test]
    fn test_validate_remote_path_rejects_absolute_path() {
        let result = validate_remote_path("/abs");
        assert!(matches!(result, Err(CloudTransportError::Other(_))));
    }

    #[test]
    fn test_validate_remote_path_rejects_space() {
        let result = validate_remote_path("has space");
        assert!(matches!(result, Err(CloudTransportError::Other(_))));
    }

    #[test]
    fn test_validate_remote_path_rejects_nul() {
        let result = validate_remote_path("nul\0byte");
        assert!(matches!(result, Err(CloudTransportError::Other(_))));
    }

    #[test]
    fn test_validate_remote_prefix_accepts_empty() {
        assert_eq!(validate_remote_prefix("").unwrap(), "");
    }

    #[test]
    fn test_storage_path_has_the_bucket_and_the_folder() {
        for (bucket, folder, expected) in [
            ("bucket", "vault", "bucket/vault"),
            ("bucket", "", "bucket"),
            ("", "a/vault", "a/vault"),
            ("", "", ""),
        ] {
            assert_eq!(compose_storage_path(bucket, folder).unwrap(), expected);
        }
        for (bucket, folder) in [("/bucket", "vault"), ("bucket", "/vault"), ("a:b", "vault")] {
            let result = compose_storage_path(bucket, folder);
            assert!(matches!(result, Err(CloudTransportError::Other(_))));
        }
    }
}
