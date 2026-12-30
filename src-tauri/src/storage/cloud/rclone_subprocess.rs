//! Starts rclone for one step of a sign-in. Everything else uses a running rclone, see [`super::connection`].

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use super::CloudTransportError;
use super::rclone_error::error_from;

/// Executes the rclone sidecar with typed arguments and timeout handling. Returns what it prints.
///
/// Dropping the future stops rclone.
pub(crate) async fn run_rclone(
    binary_path: &Path,
    args: Vec<OsString>,
    timeout: Duration,
) -> Result<String, CloudTransportError> {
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

    let mut stdout = child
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
        let mut output = Vec::new();
        stdout.read_to_end(&mut output).await?;
        Ok((output, child.wait().await?))
    };
    let finished = tokio::time::timeout(timeout, work)
        .await
        .unwrap_or(Err(CloudTransportError::Timeout));

    let (output, status) = match finished {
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
    if !status.success() {
        return Err(error_from(&String::from_utf8_lossy(&stderr_bytes)));
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::run_rclone;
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
    async fn test_run_rclone_failure_has_its_message() {
        let arguments = ["status", "7", "plain failure"].map(OsString::from);
        let result = run_rclone(&fixture_binary(), arguments.to_vec(), PLENTY_OF_TIME).await;
        assert!(
            matches!(&result, Err(CloudTransportError::RcloneFailed { message }) if message == "plain failure"),
            "{result:?}"
        );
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

    /// Otherwise rclone would go on after the sign-in is cancelled, and write its config file again.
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
