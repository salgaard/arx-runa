//! Rclone subprocess runner.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use super::CloudTransportError;
use super::stderr_sanitiser::sanitise_stderr;

/// How much of rclone's output is read at once.
const OUTPUT_BUFFER_BYTES: usize = 64 * 1024;

/// Executes the rclone sidecar with typed arguments and timeout handling. Returns what it prints.
///
/// Dropping the future stops rclone.
pub(crate) async fn run_rclone(
    binary_path: &Path,
    args: Vec<OsString>,
    timeout: Duration,
) -> Result<String, CloudTransportError> {
    let mut output = Vec::new();
    run(binary_path, args, timeout, &mut output, u64::MAX).await?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// Executes the rclone sidecar as [`run_rclone`] does, and saves what it prints in the file `path`.
///
/// # Errors
/// [`CloudTransportError::TooLarge`] as soon as it prints more than `largest_size` bytes, and
/// [`CloudTransportError::NotFound`] if it prints nothing. After an error, the file isn't there.
pub(crate) async fn run_rclone_into_file(
    binary_path: &Path,
    args: Vec<OsString>,
    timeout: Duration,
    path: &Path,
    largest_size: u64,
) -> Result<(), CloudTransportError> {
    let mut file = tokio::fs::File::create(path).await?;
    let mut result = run(binary_path, args, timeout, &mut file, largest_size)
        .await
        .and_then(|size| match size {
            0 => Err(CloudTransportError::NotFound),
            _ => Ok(()),
        });
    if result.is_ok() {
        // The last bytes are written in the background, so an error for them only shows here.
        result = file.flush().await.map_err(CloudTransportError::from);
    }
    drop(file);
    if result.is_err() {
        let _ = tokio::fs::remove_file(path).await;
    }
    result
}

/// Runs rclone, writes what it prints to `output`, and returns how many bytes that are.
async fn run(
    binary_path: &Path,
    args: Vec<OsString>,
    timeout: Duration,
    output: &mut (impl AsyncWrite + Unpin + Send),
    largest_size: u64,
) -> Result<u64, CloudTransportError> {
    #[allow(unused_mut)]
    let mut command = tokio::process::Command::new(binary_path);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = command.spawn()?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CloudTransportError::Other("failed to capture rclone stdout".to_owned()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| CloudTransportError::Other("failed to capture rclone stderr".to_owned()))?;

    let stderr_task = tokio::spawn(async move {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).await?;
        Ok::<Vec<u8>, std::io::Error>(bytes)
    });
    let work = async {
        // One byte more shows that there is more than allowed.
        let limited = stdout.take(largest_size.saturating_add(1));
        let mut limited = BufReader::with_capacity(OUTPUT_BUFFER_BYTES, limited);
        let size = tokio::io::copy_buf(&mut limited, output).await?;
        if size > largest_size {
            return Err(CloudTransportError::TooLarge);
        }
        Ok((size, child.wait().await?))
    };
    let finished = tokio::time::timeout(timeout, work)
        .await
        .unwrap_or(Err(CloudTransportError::Timeout));

    let (size, status) = match finished {
        Ok(finished) => finished,
        Err(error) => {
            if let Err(error) = child.start_kill() {
                tracing::warn!(error = %error, "failed to start-kill unfinished rclone child");
            }
            if let Err(error) = tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                tracing::warn!(error = %error, "failed to reap unfinished rclone child");
            }
            stderr_task.abort();
            let _ = stderr_task.await;
            return Err(error);
        }
    };

    let stderr_bytes = stderr_task
        .await
        .map_err(|error| CloudTransportError::Other(error.to_string()))??;
    let stderr_text = String::from_utf8_lossy(&stderr_bytes).into_owned();

    let stderr_sanitised = sanitise_stderr(&stderr_text);
    match status.code() {
        Some(0) => Ok(size),
        Some(exit_code) => Err(classify_non_zero_exit(
            exit_code,
            &stderr_text,
            &stderr_sanitised,
        )),
        None => Err(CloudTransportError::RcloneProcessFailed {
            exit_code: -1,
            stderr_sanitised,
        }),
    }
}

fn classify_non_zero_exit(
    exit_code: i32,
    stderr_raw: &str,
    stderr_sanitised: &str,
) -> CloudTransportError {
    if let Some(activation_url) = google_drive_activation_url(stderr_raw) {
        tracing::warn!("the Google Drive API is turned off for this client ID");
        return CloudTransportError::GoogleDriveApiDisabled { activation_url };
    }
    if is_authentication_failure(stderr_raw) {
        tracing::warn!(
            exit_code = exit_code,
            stderr = %stderr_sanitised,
            "rclone authentication failure — check cloud credentials"
        );
        return CloudTransportError::AuthenticationFailed;
    }
    if matches!(exit_code, 3 | 4) {
        return CloudTransportError::NotFound;
    }
    tracing::warn!(
        exit_code = exit_code,
        stderr = %stderr_sanitised,
        "rclone process failed"
    );
    CloudTransportError::RcloneProcessFailed {
        exit_code,
        stderr_sanitised: stderr_sanitised.to_owned(),
    }
}

/// Returns the page for turning on the Google Drive API if Google says that it is off.
///
/// Only the project number is taken from the message, so the address is always Google's.
fn google_drive_activation_url(stderr_raw: &str) -> Option<String> {
    const PAGE: &str =
        "https://console.developers.google.com/apis/api/drive.googleapis.com/overview";
    if !stderr_raw.contains("SERVICE_DISABLED") && !stderr_raw.contains("accessNotConfigured") {
        return None;
    }
    let project: String = stderr_raw
        .split_once("overview?project=")
        .map(|(_, rest)| rest.chars().take_while(char::is_ascii_digit).collect())
        .unwrap_or_default();
    Some(if project.is_empty() {
        PAGE.to_owned()
    } else {
        format!("{PAGE}?project={project}")
    })
}

fn is_authentication_failure(stderr_raw: &str) -> bool {
    let normalized = stderr_raw.to_ascii_lowercase();
    const AUTH_FAILURE_PATTERNS: [&str; 8] = [
        "authentication failed",
        "auth failed",
        "invalid credentials",
        "access denied",
        "unauthorized",
        "authorisation failed",
        "forbidden",
        "login failed",
    ];
    AUTH_FAILURE_PATTERNS
        .iter()
        .any(|pattern| normalized.contains(pattern))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::{classify_non_zero_exit, run_rclone, run_rclone_into_file};
    use crate::storage::cloud::CloudTransportError;

    /// For tests that aren't about the timeout. Starting a program can take seconds on a busy computer.
    const PLENTY_OF_TIME: Duration = Duration::from_secs(60);

    #[cfg(unix)]
    fn fixture_binary() -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_rclone.sh");
        let metadata = std::fs::metadata(&path).expect("fixture metadata should be readable");
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).expect("fixture should be executable");
        path
    }

    #[cfg(windows)]
    fn fixture_binary() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_rclone.cmd")
    }

    #[test]
    fn test_disabled_google_drive_api_tells_the_user_where_to_turn_it_on() {
        let stderr = r#"CRITICAL: Failed to create file system for "a:b": googleapi: Error 403: Google Drive API has not been used in project 123456789 before or it is disabled. Enable it by visiting https://console.developers.google.com/apis/api/drive.googleapis.com/overview?project=123456789 then retry. Details: [ { "reason": "SERVICE_DISABLED" } ] , accessNotConfigured"#;
        let error = classify_non_zero_exit(1, stderr, stderr);
        assert_eq!(
            error.to_string(),
            "Google Drive is not turned on for your client ID yet. Open https://console.developers.google.com/apis/api/drive.googleapis.com/overview?project=123456789 and click Enable. Then wait a few minutes and try again."
        );
    }

    #[test]
    fn test_other_google_errors_are_not_taken_for_a_disabled_api() {
        let stderr = "googleapi: Error 403: User rate limit exceeded";
        assert!(matches!(
            classify_non_zero_exit(1, stderr, stderr),
            CloudTransportError::RcloneProcessFailed { .. }
        ));
    }

    #[tokio::test]
    async fn test_run_rclone_exit_zero_returns_stdout() {
        let result = run_rclone(
            &fixture_binary(),
            vec![OsString::from("ok"), OsString::from("hello")],
            PLENTY_OF_TIME,
        )
        .await
        .unwrap();
        assert_eq!(result.trim(), "hello");
    }

    #[tokio::test]
    async fn test_run_rclone_exit_three_maps_to_not_found() {
        let result = run_rclone(
            &fixture_binary(),
            vec![
                OsString::from("status"),
                OsString::from("3"),
                OsString::from("missing"),
            ],
            PLENTY_OF_TIME,
        )
        .await;
        assert!(matches!(result, Err(CloudTransportError::NotFound)));
    }

    #[tokio::test]
    async fn test_run_rclone_exit_four_maps_to_not_found() {
        let result = run_rclone(
            &fixture_binary(),
            vec![
                OsString::from("status"),
                OsString::from("4"),
                OsString::from("missing"),
            ],
            PLENTY_OF_TIME,
        )
        .await;
        assert!(matches!(result, Err(CloudTransportError::NotFound)));
    }

    #[tokio::test]
    async fn test_run_rclone_non_zero_maps_to_rclone_process_failed() {
        let result = run_rclone(
            &fixture_binary(),
            vec![
                OsString::from("status"),
                OsString::from("7"),
                OsString::from("plain failure"),
            ],
            PLENTY_OF_TIME,
        )
        .await;

        match result {
            Err(CloudTransportError::RcloneProcessFailed {
                exit_code,
                stderr_sanitised,
            }) => {
                assert_eq!(exit_code, 7);
                assert_eq!(stderr_sanitised, "plain failure");
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_run_rclone_auth_failure_maps_before_generic_process_failure() {
        let result = run_rclone(
            &fixture_binary(),
            vec![
                OsString::from("status"),
                OsString::from("7"),
                OsString::from("Authentication failed: invalid credentials"),
            ],
            PLENTY_OF_TIME,
        )
        .await;
        assert!(matches!(
            result,
            Err(CloudTransportError::AuthenticationFailed)
        ));
    }

    #[tokio::test]
    async fn test_run_rclone_auth_failure_detected_from_raw_stderr_before_sanitise() {
        let result = run_rclone(
            &fixture_binary(),
            vec![
                OsString::from("status"),
                OsString::from("7"),
                OsString::from("AUTH failed token=abc"),
            ],
            PLENTY_OF_TIME,
        )
        .await;
        assert!(matches!(
            result,
            Err(CloudTransportError::AuthenticationFailed)
        ));
    }

    #[tokio::test]
    async fn test_run_rclone_timeout_maps_to_timeout() {
        let result = run_rclone(
            &fixture_binary(),
            vec![OsString::from("sleep"), OsString::from("10000")],
            Duration::from_millis(100),
        )
        .await;
        assert!(matches!(result, Err(CloudTransportError::Timeout)));
    }

    /// Verifies that only a complete output of an allowed size is saved.
    #[tokio::test]
    async fn test_run_rclone_into_file_only_saves_an_allowed_output() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("output");
        let arguments = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
        let binary = fixture_binary();
        // The line break is part of it, and Windows has two characters for that.
        let hello = run_rclone(&binary, arguments(&["ok", "hello"]), PLENTY_OF_TIME)
            .await
            .unwrap();
        let length = hello.len() as u64;

        for (words, largest_size, expected) in [
            (["ok", "hello", ""], length, None),
            (
                ["ok", "hello", ""],
                length - 1,
                Some("the file in the cloud is larger than allowed"),
            ),
            (
                ["status", "7", "failed"],
                length,
                Some("rclone process failed with exit code 7"),
            ),
            (
                ["status", "0", "nothing printed"],
                length,
                Some("blob not found at remote path"),
            ),
        ] {
            let result = run_rclone_into_file(
                &binary,
                arguments(&words),
                PLENTY_OF_TIME,
                &path,
                largest_size,
            )
            .await;

            let error = result.err().map(|error| error.to_string());
            assert_eq!(error.as_deref(), expected, "{words:?}");
            assert_eq!(path.exists(), expected.is_none(), "{words:?}");
            if expected.is_none() {
                assert_eq!(std::fs::read_to_string(&path).unwrap(), hello);
                std::fs::remove_file(&path).unwrap();
            }
        }
    }

    /// Otherwise rclone would go on after the vault is locked, and it writes its config file
    /// again when it renews a login.
    #[tokio::test]
    async fn test_run_rclone_stops_when_the_caller_stops_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let written_later = directory.path().join("written-later");
        let binary = fixture_binary();
        let run = run_rclone(
            &binary,
            vec![OsString::from("write-later"), written_later.clone().into()],
            Duration::from_secs(10),
        );
        let stopped = tokio::time::timeout(Duration::from_millis(300), run).await;
        assert!(stopped.is_err(), "rclone must still be running here");

        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!written_later.exists());
    }
}
