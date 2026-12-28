//! rclone remotes built from credentials inside a received share package.
//!
//! The values come from whoever made the package, and the package format does not
//! prove who that is. Every value is therefore validated before it is written to an
//! rclone configuration file. All code that turns received credentials into rclone
//! configuration must go through this module.

use serde_json::Value;

use crate::sharing::error::SharingError;
use crate::storage::cloud::remote_path::validate_remote_root_component;

/// rclone replaces `%(name)s` in its configuration with the value of `name`. A value that refers to itself can
/// fill the memory.
const REFERENCE_START: &str = "%(";

/// Google Drive access requested for a received share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DriveScope {
    /// Download only.
    ReadOnly,
    /// Download and receipt upload.
    ReadWrite,
}

impl DriveScope {
    fn as_rclone_value(self) -> &'static str {
        match self {
            Self::ReadOnly => "drive.readonly",
            Self::ReadWrite => "drive",
        }
    }
}

/// A validated rclone remote for a received share.
pub(crate) struct ReceivedRemote {
    /// Content of the temporary rclone configuration file.
    pub(crate) config: String,
    /// Remote root, such as `name:bucket/prefix`, without a trailing slash.
    pub(crate) root: String,
}

/// Builds the Backblaze B2 remote for a received share.
///
/// # Errors
/// Returns [`SharingError::InvalidSharePackage`] if a field is missing or contains
/// characters that are not allowed.
pub(crate) fn b2_remote(
    remote_name: &'static str,
    endpoint: &Value,
) -> Result<ReceivedRemote, SharingError> {
    let key_id = credential_field(endpoint, "key_id")?;
    let application_key = credential_field(endpoint, "application_key")?;
    let bucket = path_field(endpoint, "bucket")?;
    let path_prefix = path_field(endpoint, "path_prefix")?;

    Ok(ReceivedRemote {
        config: format!(
            "[{remote_name}]\ntype = b2\naccount = {key_id}\nkey = {application_key}\n"
        ),
        root: format!("{remote_name}:{bucket}/{path_prefix}"),
    })
}

/// Builds the Google Drive remote for a received share.
///
/// # Errors
/// Returns [`SharingError::InvalidSharePackage`] if a field is missing or contains
/// characters that are not allowed, or if the service account is not a JSON object.
pub(crate) fn drive_remote(
    remote_name: &'static str,
    scope: DriveScope,
    endpoint: &Value,
) -> Result<ReceivedRemote, SharingError> {
    let folder_id = credential_field(endpoint, "folder_id")?;
    // Serialising the parsed object again gives one line, because JSON escapes
    // every line break inside a string.
    let service_account =
        serde_json::from_str::<Value>(text_field(endpoint, "sa_credentials_json")?)
            .ok()
            .filter(Value::is_object)
            .and_then(|parsed| serde_json::to_string(&parsed).ok())
            .filter(|service_account| !service_account.contains(REFERENCE_START))
            .ok_or(SharingError::InvalidSharePackage)?;

    Ok(ReceivedRemote {
        config: format!(
            "[{remote_name}]\ntype = drive\nscope = {}\n\
             service_account_credentials = {service_account}\n\
             root_folder_id = {folder_id}\n",
            scope.as_rclone_value()
        ),
        root: format!("{remote_name}:"),
    })
}

/// Validates the credentials of a share package before it is stored.
///
/// Providers without embedded credentials are accepted here. They never reach an
/// rclone configuration file.
///
/// # Errors
/// Returns [`SharingError::InvalidSharePackage`] if the credentials are not valid.
pub(crate) fn validate_received_endpoint(endpoint: &Value) -> Result<(), SharingError> {
    match endpoint.get("provider").and_then(Value::as_str) {
        Some("b2") => b2_remote("validate", endpoint).map(drop),
        Some("drive") => drive_remote("validate", DriveScope::ReadOnly, endpoint).map(drop),
        _ => Ok(()),
    }
}

fn text_field<'a>(endpoint: &'a Value, field: &str) -> Result<&'a str, SharingError> {
    endpoint
        .get(field)
        .and_then(Value::as_str)
        .ok_or(SharingError::InvalidSharePackage)
}

/// Returns an identifier or key that is safe as a single rclone configuration value.
///
/// Only visible ASCII is allowed, so whitespace and line breaks are rejected. Quote
/// characters and references are rejected because rclone's configuration parser gives them meaning.
fn credential_field<'a>(endpoint: &'a Value, field: &str) -> Result<&'a str, SharingError> {
    let value = text_field(endpoint, field)?;
    let is_allowed =
        |character: char| character.is_ascii_graphic() && !matches!(character, '"' | '\'' | '`');
    if value.is_empty() || !value.chars().all(is_allowed) || value.contains(REFERENCE_START) {
        return Err(SharingError::InvalidSharePackage);
    }
    Ok(value)
}

/// Returns a bucket or prefix without trailing slashes.
fn path_field<'a>(endpoint: &'a Value, field: &str) -> Result<&'a str, SharingError> {
    let value = text_field(endpoint, field)?.trim_end_matches('/');
    validate_remote_root_component(field, value, false)
        .map_err(|_| SharingError::InvalidSharePackage)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{DriveScope, b2_remote, drive_remote, validate_received_endpoint};
    use crate::sharing::error::SharingError;

    fn b2_endpoint() -> Value {
        json!({
            "provider": "b2",
            "bucket": "my-bucket",
            "key_id": "0021a2b3c4d5e6f0000000001",
            "application_key": "K002abcDEF123+/xyz=",
            "path_prefix": "shared/7d0f9a52-3f0c-4a53-9d5e-0c7f8f2f3a11/",
        })
    }

    fn drive_endpoint() -> Value {
        json!({
            "provider": "drive",
            "folder_id": "1AbC_dEf-GhI",
            "sa_credentials_json":
                "{\n  \"client_email\": \"sa@example.com\",\n  \"private_key\": \"line one\\nline two\\n\"\n}",
            "path_prefix": "shared/7d0f9a52-3f0c-4a53-9d5e-0c7f8f2f3a11/",
        })
    }

    fn with_field(mut endpoint: Value, field: &str, value: &str) -> Value {
        endpoint[field] = json!(value);
        endpoint
    }

    fn is_rejected<T>(result: Result<T, SharingError>) -> bool {
        matches!(result, Err(SharingError::InvalidSharePackage))
    }

    #[test]
    fn test_b2_remote_builds_expected_config_and_root() {
        let remote = b2_remote("arxshare-dl", &b2_endpoint()).expect("valid endpoint");
        assert_eq!(
            remote.config,
            "[arxshare-dl]\ntype = b2\naccount = 0021a2b3c4d5e6f0000000001\nkey = K002abcDEF123+/xyz=\n"
        );
        assert_eq!(
            remote.root,
            "arxshare-dl:my-bucket/shared/7d0f9a52-3f0c-4a53-9d5e-0c7f8f2f3a11"
        );
    }

    #[test]
    fn test_drive_remote_writes_service_account_on_one_line() {
        let remote = drive_remote("arxshare-gdl", DriveScope::ReadOnly, &drive_endpoint())
            .expect("valid endpoint");
        assert_eq!(remote.config.lines().count(), 5);
        assert!(remote.config.contains("scope = drive.readonly\n"));
        assert!(remote.config.ends_with("root_folder_id = 1AbC_dEf-GhI\n"));
        assert_eq!(remote.root, "arxshare-gdl:");
    }

    #[test]
    fn test_drive_remote_read_write_scope_is_writable() {
        let remote = drive_remote("arxshare-rcpt", DriveScope::ReadWrite, &drive_endpoint())
            .expect("valid endpoint");
        assert!(remote.config.contains("scope = drive\n"));
    }

    #[test]
    fn test_every_b2_field_rejects_line_breaks_and_control_characters() {
        for field in ["key_id", "application_key", "bucket", "path_prefix"] {
            for value in [
                "a\nb",
                "a\rb",
                "a\r\nb",
                "a\0b",
                "a\tb",
                "\na",
                "a\n",
                "a\u{2028}b",
            ] {
                let endpoint = with_field(b2_endpoint(), field, value);
                assert!(
                    is_rejected(b2_remote("test", &endpoint)),
                    "{field}: {value:?}"
                );
                assert!(
                    is_rejected(validate_received_endpoint(&endpoint)),
                    "{field}: {value:?}"
                );
            }
        }
    }

    #[test]
    fn test_drive_folder_id_rejects_line_breaks_and_control_characters() {
        for value in [
            "a\nb",
            "a\rb",
            "a\r\nb",
            "a\0b",
            "a\tb",
            "\na",
            "a\n",
            "a\u{2028}b",
        ] {
            let endpoint = with_field(drive_endpoint(), "folder_id", value);
            for scope in [DriveScope::ReadOnly, DriveScope::ReadWrite] {
                assert!(
                    is_rejected(drive_remote("test", scope, &endpoint)),
                    "{value:?}"
                );
            }
            assert!(
                is_rejected(validate_received_endpoint(&endpoint)),
                "{value:?}"
            );
        }
    }

    #[test]
    fn test_credentials_reject_quotes_spaces_and_empty_values() {
        for value in ["", " ", "a b", "\"a\"", "'a'", "`a`"] {
            for field in ["key_id", "application_key"] {
                let endpoint = with_field(b2_endpoint(), field, value);
                assert!(
                    is_rejected(b2_remote("test", &endpoint)),
                    "{field}: {value:?}"
                );
            }
            let endpoint = with_field(drive_endpoint(), "folder_id", value);
            assert!(
                is_rejected(drive_remote("test", DriveScope::ReadOnly, &endpoint)),
                "{value:?}"
            );
        }
    }

    /// rclone replaces `%(name)s` with another value of its configuration. A value that names itself twice grows
    /// until the memory is full.
    #[test]
    fn test_credentials_reject_references_to_other_values() {
        for field in ["key_id", "application_key"] {
            let endpoint = with_field(b2_endpoint(), field, "%(key)s%(key)s");
            assert!(is_rejected(b2_remote("test", &endpoint)), "{field}");
            assert!(is_rejected(validate_received_endpoint(&endpoint)));
        }
        for (field, value) in [
            ("folder_id", "%(root_folder_id)s"),
            ("sa_credentials_json", r#"{ "client_email": "%(scope)s" }"#),
            (
                "sa_credentials_json",
                r#"{ "client_email": "\u0025(scope)s" }"#,
            ),
        ] {
            let endpoint = with_field(drive_endpoint(), field, value);
            let remote = drive_remote("test", DriveScope::ReadOnly, &endpoint);
            assert!(is_rejected(remote), "{field}: {value}");
        }

        // Real service accounts have such an address.
        let address = r#"{ "client_x509_cert_url": "https://example.com/sa%40example.com" }"#;
        let endpoint = with_field(drive_endpoint(), "sa_credentials_json", address);
        assert!(drive_remote("test", DriveScope::ReadOnly, &endpoint).is_ok());
    }

    #[test]
    fn test_paths_reject_traversal_and_remote_syntax() {
        for field in ["bucket", "path_prefix"] {
            for value in [
                "",
                "/",
                "../other",
                "a/../b",
                "/absolute",
                "a//b",
                "name:path",
                "a\\b",
            ] {
                let endpoint = with_field(b2_endpoint(), field, value);
                assert!(
                    is_rejected(b2_remote("test", &endpoint)),
                    "{field}: {value:?}"
                );
            }
        }
    }

    #[test]
    fn test_service_account_must_be_a_json_object() {
        for value in ["", "not json", "\"text\"", "[]", "null", "{} extra"] {
            let endpoint = with_field(drive_endpoint(), "sa_credentials_json", value);
            assert!(
                is_rejected(drive_remote("test", DriveScope::ReadOnly, &endpoint)),
                "{value:?}"
            );
        }
    }

    #[test]
    fn test_missing_fields_are_rejected() {
        for field in ["key_id", "application_key", "bucket", "path_prefix"] {
            let mut endpoint = b2_endpoint();
            endpoint.as_object_mut().expect("object").remove(field);
            assert!(is_rejected(b2_remote("test", &endpoint)), "{field}");
        }
        for field in ["folder_id", "sa_credentials_json"] {
            let mut endpoint = drive_endpoint();
            endpoint.as_object_mut().expect("object").remove(field);
            assert!(
                is_rejected(drive_remote("test", DriveScope::ReadOnly, &endpoint)),
                "{field}"
            );
        }
    }

    #[test]
    fn test_validate_received_endpoint_accepts_valid_and_credential_free_endpoints() {
        for endpoint in [
            b2_endpoint(),
            drive_endpoint(),
            json!({}),
            Value::Null,
            json!({ "path_prefix": "shared/abc/" }),
        ] {
            assert!(validate_received_endpoint(&endpoint).is_ok(), "{endpoint}");
        }
    }
}
