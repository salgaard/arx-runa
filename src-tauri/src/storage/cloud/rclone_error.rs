//! What rclone's error texts mean.

use super::CloudTransportError;
use super::stderr_sanitiser::sanitise_stderr;

/// Turns an error text of rclone into an error, and logs it without the parts that can have a login in them.
pub(super) fn error_from(text: &str) -> CloudTransportError {
    let message = sanitise_stderr(text);
    if let Some(activation_url) = google_drive_activation_url(text) {
        tracing::warn!("the Google Drive API is turned off for this client ID");
        return CloudTransportError::GoogleDriveApiDisabled { activation_url };
    }
    // Before the login: if a firewall blocks rclone, Windows says that the access is "forbidden".
    if is_connection_failure(text) {
        tracing::warn!(%message, "the storage can't be reached");
        return CloudTransportError::Unreachable { message };
    }
    if is_authentication_failure(text) {
        tracing::warn!(%message, "the storage refuses the login");
        return CloudTransportError::AuthenticationFailed;
    }
    tracing::warn!(%message, "rclone failed");
    CloudTransportError::RcloneFailed { message }
}

/// Returns the page for turning on the Google Drive API if Google says that it is off.
///
/// Only the project number is taken from the message, so the address is always Google's.
fn google_drive_activation_url(text: &str) -> Option<String> {
    const PAGE: &str =
        "https://console.developers.google.com/apis/api/drive.googleapis.com/overview";
    if !text.contains("SERVICE_DISABLED") && !text.contains("accessNotConfigured") {
        return None;
    }
    let project: String = text
        .split_once("overview?project=")
        .map(|(_, rest)| rest.chars().take_while(char::is_ascii_digit).collect())
        .unwrap_or_default();
    Some(if project.is_empty() {
        PAGE.to_owned()
    } else {
        format!("{PAGE}?project={project}")
    })
}

/// Whether there was no connection, or it was cut. Go, in which rclone is written, uses the same words for all
/// storages.
fn is_connection_failure(text: &str) -> bool {
    let normalized = text.to_ascii_lowercase();
    const CONNECTION_FAILURE_PATTERNS: [&str; 10] = [
        "dial tcp",
        "no such host",
        "connection reset",
        "forcibly closed",
        // On Windows, after the computer has slept.
        "connection was aborted",
        "broken pipe",
        "use of closed network connection",
        "unexpected eof",
        // Also while it waits for an answer.
        "timeout",
        "deadline exceeded",
    ];
    // Only the word alone at the end, because a file can have it in its name.
    normalized.trim_end().ends_with(": eof")
        || CONNECTION_FAILURE_PATTERNS
            .iter()
            .any(|pattern| normalized.contains(pattern))
}

fn is_authentication_failure(text: &str) -> bool {
    let normalized = text.to_ascii_lowercase();
    const AUTH_FAILURE_PATTERNS: [&str; 10] = [
        "authentication failed",
        "auth failed",
        "invalid credentials",
        "access denied",
        "unauthorized",
        "authorisation failed",
        "forbidden",
        "login failed",
        // The two answers of S3 to a wrong key.
        "signaturedoesnotmatch",
        "invalidaccesskeyid",
    ];
    AUTH_FAILURE_PATTERNS
        .iter()
        .any(|pattern| normalized.contains(pattern))
}

#[cfg(test)]
mod tests {
    use super::error_from;
    use crate::storage::cloud::CloudTransportError;

    #[test]
    fn test_disabled_google_drive_api_tells_the_user_where_to_turn_it_on() {
        let text = r#"CRITICAL: Failed to create file system for "a:b": googleapi: Error 403: Google Drive API has not been used in project 123456789 before or it is disabled. Enable it by visiting https://console.developers.google.com/apis/api/drive.googleapis.com/overview?project=123456789 then retry. Details: [ { "reason": "SERVICE_DISABLED" } ] , accessNotConfigured"#;
        assert_eq!(
            error_from(text).to_string(),
            "Google Drive is not turned on for your client ID yet. Open https://console.developers.google.com/apis/api/drive.googleapis.com/overview?project=123456789 and click Enable. Then wait a few minutes and try again."
        );
    }

    #[test]
    fn test_other_google_errors_are_not_taken_for_a_disabled_api() {
        let error = error_from("googleapi: Error 403: User rate limit exceeded");
        assert!(matches!(error, CloudTransportError::RcloneFailed { .. }));
    }

    /// The part with the login is only left out of the message, and not when the meaning is looked for.
    #[test]
    fn test_refused_login_is_recognised_without_showing_it() {
        let error = error_from("AUTH failed token=abc");
        assert!(matches!(error, CloudTransportError::AuthenticationFailed));
        let CloudTransportError::RcloneFailed { message } = error_from("no space\ntoken=abc")
        else {
            panic!("this isn't about the login");
        };
        assert_eq!(message, "no space");
    }

    /// The user must check the network then, and not the login or the settings.
    #[test]
    fn test_lost_connections_are_recognised() {
        // From the bundled rclone. The last one is from Windows, when a firewall blocks it.
        for text in [
            "Propfind \"http://nas/\": dial tcp: lookup nas: no such host",
            "couldn't fetch token: Post \"https://oauth2.googleapis.com/token\": dial tcp 1.2.3.4:443: i/o timeout",
            "Propfind \"http://nas/\": net/http: timeout awaiting response headers",
            "Get \"https://nas/\": context deadline exceeded",
            "Post \"https://nas/\": EOF",
            "wsasend: An established connection was aborted by the software in your host machine.",
            "read tcp 1.2.3.4:5: wsarecv: An existing connection was forcibly closed by the remote host.",
            "dial tcp 1.2.3.4:443: connectex: An attempt was made to access a socket in a way forbidden by its \
             access permissions.",
        ] {
            let error = error_from(text);
            assert!(
                matches!(error, CloudTransportError::Unreachable { .. }),
                "{text}: {error:?}"
            );
        }
        let full =
            error_from("googleapi: Error 403: The user's Drive storage quota has been exceeded.");
        assert!(matches!(full, CloudTransportError::RcloneFailed { .. }));
    }
}
