//! Logins built from credentials inside a received share package.
//!
//! The values come from whoever made the package, and the package format does not
//! prove who that is. Every value is therefore validated before rclone gets it. All code
//! that turns received credentials into a login must go through this module.

use serde_json::Value;

use crate::sharing::error::SharingError;
use crate::storage::cloud::login::Login;
use crate::storage::cloud::remote_path::validate_remote_root_component;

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

/// A validated way to the folder of a received share.
#[derive(Debug)]
pub(crate) struct ReceivedRemote {
    pub(crate) login: Login,
    /// The folder of the share, with the bucket in front if there is one. It can be empty: a login for Google
    /// Drive starts there already.
    pub(crate) folder: String,
}

/// Builds the way to a received share.
///
/// Returns `None` for a provider without embedded credentials.
///
/// # Errors
/// Returns [`SharingError::InvalidSharePackage`] if a field is missing or contains
/// characters that are not allowed.
pub(crate) fn received_remote(
    scope: DriveScope,
    endpoint: &Value,
) -> Result<Option<ReceivedRemote>, SharingError> {
    match endpoint.get("provider").and_then(Value::as_str) {
        Some("b2") => b2_remote(endpoint).map(Some),
        Some("drive") => drive_remote(scope, endpoint).map(Some),
        _ => Ok(None),
    }
}

fn b2_remote(endpoint: &Value) -> Result<ReceivedRemote, SharingError> {
    let key_id = credential_field(endpoint, "key_id")?;
    let application_key = credential_field(endpoint, "application_key")?;
    let bucket = path_field(endpoint, "bucket")?;
    let path_prefix = path_field(endpoint, "path_prefix")?;

    Ok(ReceivedRemote {
        login: Login::new("b2", [("account", key_id), ("key", application_key)]),
        folder: format!("{bucket}/{path_prefix}"),
    })
}

fn drive_remote(scope: DriveScope, endpoint: &Value) -> Result<ReceivedRemote, SharingError> {
    let folder_id = credential_field(endpoint, "folder_id")?;
    // Serialising the parsed object again gives one line, because JSON escapes
    // every line break inside a string.
    let service_account =
        serde_json::from_str::<Value>(text_field(endpoint, "sa_credentials_json")?)
            .ok()
            .filter(Value::is_object)
            .and_then(|parsed| serde_json::to_string(&parsed).ok())
            .ok_or(SharingError::InvalidSharePackage)?;

    Ok(ReceivedRemote {
        login: Login::new(
            "drive",
            [
                ("scope", scope.as_rclone_value()),
                ("service_account_credentials", &service_account),
                ("root_folder_id", folder_id),
            ],
        ),
        folder: String::new(),
    })
}

/// Validates the credentials of a share package before it is stored.
///
/// Providers without embedded credentials are accepted here, because rclone never gets them.
///
/// # Errors
/// Returns [`SharingError::InvalidSharePackage`] if the credentials are not valid.
pub(crate) fn validate_received_endpoint(endpoint: &Value) -> Result<(), SharingError> {
    received_remote(DriveScope::ReadOnly, endpoint).map(drop)
}

fn text_field<'a>(endpoint: &'a Value, field: &str) -> Result<&'a str, SharingError> {
    endpoint
        .get(field)
        .and_then(Value::as_str)
        .ok_or(SharingError::InvalidSharePackage)
}

/// Returns an identifier or a key. They only have visible ASCII characters, so anything else isn't one.
fn credential_field<'a>(endpoint: &'a Value, field: &str) -> Result<&'a str, SharingError> {
    let value = text_field(endpoint, field)?;
    if value.is_empty() || !value.chars().all(|character| character.is_ascii_graphic()) {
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
    use crate::storage::cloud::login::Login;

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
    fn test_b2_remote_has_the_login_and_the_folder() {
        let remote = b2_remote(&b2_endpoint()).expect("valid endpoint");
        let settings = [
            ("account", "0021a2b3c4d5e6f0000000001"),
            ("key", "K002abcDEF123+/xyz="),
        ];
        assert_eq!(remote.login, Login::new("b2", settings));
        assert_eq!(
            remote.folder,
            "my-bucket/shared/7d0f9a52-3f0c-4a53-9d5e-0c7f8f2f3a11"
        );
    }

    #[test]
    fn test_drive_remote_only_may_write_if_it_must() {
        for (scope, expected) in [
            (DriveScope::ReadOnly, "drive.readonly"),
            (DriveScope::ReadWrite, "drive"),
        ] {
            let remote = drive_remote(scope, &drive_endpoint()).expect("valid endpoint");
            assert_eq!(remote.login.get("scope"), Some(expected));
            assert_eq!(remote.login.get("root_folder_id"), Some("1AbC_dEf-GhI"));
            let service_account = remote.login.get("service_account_credentials").unwrap();
            assert_eq!(service_account.lines().count(), 1);
            assert_eq!(remote.folder, "");
        }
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
                assert!(is_rejected(b2_remote(&endpoint)), "{field}: {value:?}");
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
                assert!(is_rejected(drive_remote(scope, &endpoint)), "{value:?}");
            }
            assert!(
                is_rejected(validate_received_endpoint(&endpoint)),
                "{value:?}"
            );
        }
    }

    #[test]
    fn test_credentials_reject_spaces_and_empty_values() {
        for value in ["", " ", "a b"] {
            for field in ["key_id", "application_key"] {
                let endpoint = with_field(b2_endpoint(), field, value);
                assert!(is_rejected(b2_remote(&endpoint)), "{field}: {value:?}");
            }
            let endpoint = with_field(drive_endpoint(), "folder_id", value);
            assert!(
                is_rejected(drive_remote(DriveScope::ReadOnly, &endpoint)),
                "{value:?}"
            );
        }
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
                assert!(is_rejected(b2_remote(&endpoint)), "{field}: {value:?}");
            }
        }
    }

    #[test]
    fn test_service_account_must_be_a_json_object() {
        for value in ["", "not json", "\"text\"", "[]", "null", "{} extra"] {
            let endpoint = with_field(drive_endpoint(), "sa_credentials_json", value);
            assert!(
                is_rejected(drive_remote(DriveScope::ReadOnly, &endpoint)),
                "{value:?}"
            );
        }
    }

    #[test]
    fn test_missing_fields_are_rejected() {
        for field in ["key_id", "application_key", "bucket", "path_prefix"] {
            let mut endpoint = b2_endpoint();
            endpoint.as_object_mut().expect("object").remove(field);
            assert!(is_rejected(b2_remote(&endpoint)), "{field}");
        }
        for field in ["folder_id", "sa_credentials_json"] {
            let mut endpoint = drive_endpoint();
            endpoint.as_object_mut().expect("object").remove(field);
            assert!(
                is_rejected(drive_remote(DriveScope::ReadOnly, &endpoint)),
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
