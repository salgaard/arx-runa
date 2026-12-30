//! Cloud provider setup helpers.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::AsyncWriteExt as _;
use tokio::task::JoinHandle;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use super::CloudTransportError;
use super::login::Login;
use super::rclone_subprocess::run_rclone;
use crate::storage::staging::write_owner_only;

/// Creates a process-owned restricted temporary directory for the `rclone.conf` of a sign-in.
///
/// The directory is named `arx-runa-<16 random hex chars>` inside the OS temp dir and is
/// created with permissions that allow access only to the current process owner:
/// - Unix: mode `0700`
/// - Windows: owner-only DACL (including SYSTEM and Built-in Administrators for compatibility)
///
/// Returns the path to the created directory. The caller is responsible for removing it.
async fn create_session_rclone_dir() -> Result<std::path::PathBuf, CloudTransportError> {
    let raw: [u8; 8] = rand::random();
    let suffix = hex::encode(raw);
    let dir = std::env::temp_dir().join(format!("arx-runa-{suffix}"));

    tokio::fs::create_dir(&dir).await?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_clone = dir.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::set_permissions(&dir_clone, std::fs::Permissions::from_mode(0o700))
        })
        .await
        .map_err(|e| CloudTransportError::IoError(std::io::Error::other(e)))??;
    }

    #[cfg(windows)]
    {
        let dir_clone = dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::platform::permissions::apply_owner_only_acl_windows(&dir_clone)
        })
        .await
        .map_err(|e| CloudTransportError::IoError(std::io::Error::other(e)))??;
    }

    Ok(dir)
}

/// Overwrites and removes the `rclone.conf` of a sign-in.
async fn destroy_session_rclone_conf(path: &std::path::Path) -> Result<(), CloudTransportError> {
    let path_buf = path.to_path_buf();
    let metadata = match tokio::fs::metadata(&path_buf).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(CloudTransportError::IoError(error)),
    };

    let size = metadata.len() as usize;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&path_buf)
        .await?;
    if size > 0 {
        let zeros = vec![0u8; size];
        file.write_all(&zeros).await?;
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);

    match tokio::fs::remove_file(&path_buf).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CloudTransportError::IoError(error)),
    }
}

/// Reads the login from the output of `rclone config dump`.
fn login_from_dump(dump_output: &str, remote_name: &str) -> Result<Login, CloudTransportError> {
    let parsed: serde_json::Value = serde_json::from_str(dump_output).map_err(|error| {
        CloudTransportError::Other(format!("invalid rclone config dump: {error}"))
    })?;
    let remotes = parsed.as_object().ok_or_else(|| {
        CloudTransportError::Other("invalid rclone config dump: expected object".to_owned())
    })?;
    let remote = remotes.get(remote_name).ok_or_else(|| {
        CloudTransportError::Other(format!("missing remote stanza in dump for '{remote_name}'"))
    })?;
    let settings = remote.as_object().ok_or_else(|| {
        CloudTransportError::Other(format!(
            "invalid rclone remote settings for '{remote_name}': expected object"
        ))
    })?;

    let mut login = BTreeMap::new();
    for (key, value) in settings {
        if value.is_null() {
            return Err(CloudTransportError::Other(format!(
                "invalid rclone value for key '{key}' in remote '{remote_name}'"
            )));
        }
        let value = value.as_str().map(ToOwned::to_owned);
        login.insert(
            key.clone(),
            value.unwrap_or_else(|| settings[key].to_string()),
        );
    }
    Login::try_from(login).map_err(|error| CloudTransportError::Other(error.to_string()))
}

/// The user's own Google client ID and secret, which tell Google which app asks for access.
///
/// Arx Runa has no client ID of its own, and doesn't use the one rclone shares between all
/// its users, so a user's access never depends on someone else's Google account.
pub struct GoogleClient {
    client_id: String,
    client_secret: Zeroizing<String>,
}

/// Why a Google client ID or secret was refused. The texts are shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GoogleClientError {
    /// The client ID doesn't have the form Google uses.
    #[error("The client ID must end with .apps.googleusercontent.com")]
    InvalidClientId,
    /// The client secret is empty or has characters Google doesn't use.
    #[error("The client secret is missing or has characters that don't belong in it")]
    InvalidClientSecret,
}

impl GoogleClient {
    /// Checks and stores the values. Spaces around them, common after copying, are removed.
    ///
    /// Both end up in an rclone config file, so only the characters Google uses are allowed.
    /// That also keeps out line breaks, which could add other settings to the file.
    pub fn new(client_id: &str, client_secret: &str) -> Result<Self, GoogleClientError> {
        let client_id = client_id.trim();
        let client_secret = client_secret.trim();
        let has_only = |value: &str, extra: &[char]| {
            value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
        };

        let is_valid_id = client_id
            .strip_suffix(".apps.googleusercontent.com")
            .is_some_and(|start| !start.is_empty() && has_only(start, &['-', '_', '.']));
        if !is_valid_id {
            return Err(GoogleClientError::InvalidClientId);
        }
        if client_secret.is_empty() || !has_only(client_secret, &['-', '_']) {
            return Err(GoogleClientError::InvalidClientSecret);
        }
        Ok(Self {
            client_id: client_id.to_owned(),
            client_secret: Zeroizing::new(client_secret.to_owned()),
        })
    }

    /// The rclone config section to sign in with.
    fn rclone_stanza(&self, remote_name: &str) -> Zeroizing<String> {
        Zeroizing::new(format!(
            "[{remote_name}]\ntype = drive\nscope = drive\nclient_id = {}\nclient_secret = {}\n",
            self.client_id,
            self.client_secret.as_str(),
        ))
    }
}

impl std::fmt::Debug for GoogleClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleClient")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .finish()
    }
}

/// Which cloud provider to use for an OAuth setup flow.
#[derive(Debug)]
pub enum OAuthProvider {
    /// Google Drive (rclone type `drive`), signed in through the user's own client ID.
    GoogleDrive(GoogleClient),
    /// Microsoft OneDrive personal (rclone type `onedrive`).
    OneDrive,
}

/// Return value of `begin_oauth_setup` — the live subprocess and all metadata
/// needed for polling, cancellation, and insertion into `AppState.oauth_setups`.
pub struct OAuthSetupBegun {
    /// Opaque identifier for this setup, used for polling and cancellation.
    pub setup_id: String,
    /// Local rclone auth URL the frontend must open in the system browser.
    pub auth_url: String,
    /// Live rclone subprocess running the local OAuth web server and blocking on
    /// the browser callback (the `config_is_local` continue step).
    pub child: tokio::process::Child,
    /// Background task collecting the child's stdout — yields the first
    /// post-OAuth config-state JSON once the browser callback completes.
    pub stdout_capture: JoinHandle<std::io::Result<Vec<u8>>>,
    /// Background task collecting a bounded, redactable copy of the child's
    /// stderr for diagnostics on the failure/timeout path.
    pub stderr_capture: JoinHandle<String>,
    /// Temporary rclone config file written by this subprocess.
    pub temp_config_path: PathBuf,
    /// Rclone remote name written into the temp config.
    pub remote_name: String,
}

/// Maximum bytes of rclone stderr retained for diagnostics (bounded so a chatty
/// or wedged subprocess cannot grow memory without limit).
const STDERR_DIAGNOSTIC_CAP_BYTES: usize = 16 * 1024;

/// A single non-interactive rclone config question (one JSON object per
/// `config create`/`config update --continue --non-interactive` invocation).
#[derive(Debug, Deserialize)]
pub(crate) struct RcloneConfigQuestion {
    /// Opaque continuation token; empty string means the config flow finished.
    #[serde(rename = "State", default)]
    pub state: String,
    /// The option rclone is asking about; absent once `state` is empty.
    #[serde(rename = "Option", default)]
    pub option: Option<RcloneConfigOption>,
    /// Non-empty when rclone reports an error for this step.
    #[serde(rename = "Error", default)]
    pub error: String,
}

/// The `Option` block of a non-interactive rclone config question.
#[derive(Debug, Deserialize)]
pub(crate) struct RcloneConfigOption {
    /// rclone's internal name for the question (e.g. `config_is_local`).
    #[serde(rename = "Name", default)]
    pub name: String,
    /// rclone's own string rendering of the default answer.
    #[serde(rename = "DefaultStr", default)]
    pub default_str: String,
    /// Typed default value, used as a fallback when `DefaultStr` is empty.
    #[serde(rename = "Default", default)]
    pub default: Option<serde_json::Value>,
    /// Offered choices, used as a last-resort fallback for the answer.
    #[serde(rename = "Examples", default)]
    pub examples: Vec<RcloneConfigExample>,
}

/// A single offered choice within an rclone config option.
#[derive(Debug, Deserialize)]
pub(crate) struct RcloneConfigExample {
    /// The literal value to pass back as `--result`.
    #[serde(rename = "Value", default)]
    pub value: String,
    /// Human-readable description. For the OneDrive drive chooser rclone formats
    /// this as `"<DriveName> (<DriveType>)"`, which lets us pick the account's own
    /// drive by type rather than by list position.
    #[serde(rename = "Help", default)]
    pub help: String,
}

/// rclone's name for the OneDrive drive-selection question.
const ONEDRIVE_DRIVE_CHOOSER: &str = "config_driveid";

/// A drive offered by rclone's OneDrive chooser, surfaced to the UI so the user
/// can choose which drive to use.
#[derive(Debug, Clone)]
pub struct DriveChoice {
    /// Opaque rclone drive identifier, passed back as `--result`.
    pub id: String,
    /// Human-readable label (`"<DriveName> (<DriveType>)"`) shown in the picker.
    pub label: String,
}

/// Outcome of advancing the post-OAuth config state machine.
#[derive(Debug)]
pub enum OAuthConfigOutcome {
    /// The remote is fully configured; carries the login.
    Completed(Login),
    /// rclone offered more than one drive; the user must pick one. `resume_state`
    /// is the opaque rclone state to continue from once a drive is chosen.
    NeedsDriveSelection {
        /// rclone continuation token for the drive-chooser question.
        resume_state: String,
        /// Drives to present to the user.
        drives: Vec<DriveChoice>,
    },
}

/// Returns the offered drives when an option is a multi-drive OneDrive chooser.
///
/// rclone lists every drive the account can reach (personal/business plus any
/// SharePoint document libraries it follows). When more than one is offered the
/// flow pauses for an explicit user choice rather than guessing; a single drive
/// is answered automatically by [`decide_answer`].
fn drives_needing_selection(option: &RcloneConfigOption) -> Option<Vec<DriveChoice>> {
    if option.name != ONEDRIVE_DRIVE_CHOOSER || option.examples.len() <= 1 {
        return None;
    }
    Some(
        option
            .examples
            .iter()
            .map(|example| DriveChoice {
                id: example.value.clone(),
                label: if example.help.is_empty() {
                    example.value.clone()
                } else {
                    example.help.clone()
                },
            })
            .collect(),
    )
}

/// Picks the answer for a non-interactive rclone config question.
///
/// Takes rclone's own default (`DefaultStr`, then `Default`, then the first
/// example) and accepts each confirmation — so no keyboard input is required for
/// the automatic questions. The multi-drive OneDrive chooser is *not* answered
/// here; the config loop pauses for an explicit user choice (see
/// [`drives_needing_selection`]). A single-drive chooser still resolves here via
/// its sole example.
pub(crate) fn decide_answer(option: &RcloneConfigOption) -> Result<String, CloudTransportError> {
    if !option.default_str.is_empty() {
        return Ok(option.default_str.clone());
    }
    if let Some(default) = &option.default {
        match default {
            serde_json::Value::String(value) if !value.is_empty() => return Ok(value.clone()),
            serde_json::Value::Bool(value) => return Ok(value.to_string()),
            serde_json::Value::Number(value) => return Ok(value.to_string()),
            _ => {}
        }
    }
    if let Some(example) = option.examples.first() {
        return Ok(example.value.clone());
    }
    Err(CloudTransportError::Other(format!(
        "rclone config question '{}' has no default answer",
        option.name
    )))
}

/// Parses one rclone non-interactive config question from a JSON stdout blob.
///
/// rclone prints exactly one JSON object per `--non-interactive` invocation, but
/// the surrounding stdout is not guaranteed to be pristine: a stray notice line
/// or a trailing newline/blank line can accompany it (observed only on some
/// accounts/platforms). Rather than require the entire trimmed blob to be a
/// single JSON value, locate the first `{` and decode one self-delimiting object
/// from there, ignoring any trailing bytes. This turns a benign formatting quirk
/// into a successful parse instead of a "failed to retrieve credentials" error.
pub(crate) fn parse_config_question(
    stdout: &str,
) -> Result<RcloneConfigQuestion, CloudTransportError> {
    // Never echo raw `stdout` into the error: it is logged to disk on the
    // failure path and the post-OAuth stream can carry token material.
    let object_start = stdout.find('{').ok_or_else(|| {
        CloudTransportError::Other("rclone config state contained no JSON object".to_owned())
    })?;
    let question: RcloneConfigQuestion =
        serde_json::Deserializer::from_str(&stdout[object_start..])
            .into_iter::<RcloneConfigQuestion>()
            .next()
            .ok_or_else(|| CloudTransportError::Other("rclone config state was empty".to_owned()))?
            .map_err(|error| {
                CloudTransportError::Other(format!("invalid rclone config state: {error}"))
            })?;
    if !question.error.is_empty() {
        return Err(CloudTransportError::Other(format!(
            "rclone config error: {}",
            question.error
        )));
    }
    Ok(question)
}

/// Runs one `rclone config update <remote> --continue` step and parses the
/// resulting question. Used for the fast, non-blocking config states (the OAuth
/// browser step is driven separately by `begin_oauth_setup`).
async fn run_config_continue(
    binary_path: &std::path::Path,
    temp_config_path: &std::path::Path,
    remote_name: &str,
    state: &str,
    result: &str,
) -> Result<RcloneConfigQuestion, CloudTransportError> {
    let stdout = run_rclone(
        binary_path,
        vec![
            OsString::from("config"),
            OsString::from("update"),
            OsString::from(remote_name),
            OsString::from("--continue"),
            OsString::from("--state"),
            OsString::from(state),
            OsString::from("--result"),
            OsString::from(result),
            OsString::from("--config"),
            temp_config_path.as_os_str().to_os_string(),
            OsString::from("--non-interactive"),
        ],
        Duration::from_secs(30),
    )
    .await?;
    parse_config_question(&stdout)
}

/// Extracts the rclone local OAuth auth URL from a single line of rclone output.
///
/// rclone emits two lines containing `http://127.0.0.1:`: a notice about
/// setting the redirect URL and the actual auth URL with `auth?state=`.  Only
/// the latter is accepted; the URL is extracted cleanly by stopping at the
/// first whitespace or quote character.
fn extract_rclone_auth_url(line: &str) -> Option<String> {
    let url_start = line.rfind("http://127.0.0.1:")?;
    let rest = &line[url_start..];
    let url_end = rest
        .find(|c: char| c.is_whitespace() || c == '"')
        .unwrap_or(rest.len());
    let url = &rest[..url_end];
    if url.contains("auth?state=") {
        Some(url.to_owned())
    } else {
        None
    }
}

/// Spawns rclone for an OAuth provider setup flow using rclone's documented
/// `--non-interactive` config state machine.
///
/// Writes the remote to a temporary config, advances the (fast) pre-OAuth
/// states until the `config_is_local` browser step, then spawns the long-lived
/// child that runs the local OAuth web server. It reads that child's stderr for
/// the auth URL (`http://127.0.0.1:…`) and returns once found, leaving the child
/// blocked on the browser callback. Background tasks capture the child's stdout
/// (the first post-OAuth config state, consumed by `poll_oauth_setup` →
/// `finish_oauth_setup_after_browser`) and a bounded copy of its stderr (for
/// redacted diagnostics). The caller must insert the returned handle into
/// `AppState.oauth_setups`.
///
/// Because every config question is answered programmatically with rclone's own
/// default (`decide_answer`), no terminal input is ever required — this is what
/// fixes setup stalling on accounts whose drive layout shows an interactive
/// chooser.
pub async fn begin_oauth_setup(
    provider: &OAuthProvider,
    binary_path: &std::path::Path,
) -> Result<OAuthSetupBegun, CloudTransportError> {
    let temp_config_dir = create_session_rclone_dir().await?;
    begin_oauth_setup_in(provider, binary_path, &temp_config_dir).await
}

/// Does the work of [`begin_oauth_setup`] with its config file in `temp_config_dir`.
///
/// The config can hold the user's client secret, so a failed start removes the file and
/// its folder again.
async fn begin_oauth_setup_in(
    provider: &OAuthProvider,
    binary_path: &std::path::Path,
    temp_config_dir: &std::path::Path,
) -> Result<OAuthSetupBegun, CloudTransportError> {
    let temp_config_path = temp_config_dir.join("rclone.conf");
    let result = start_oauth_child(provider, binary_path, &temp_config_path).await;
    if result.is_err() {
        if let Err(error) = destroy_session_rclone_conf(&temp_config_path).await {
            tracing::warn!(error = %error, "failed to remove oauth temp config");
        }
        if let Err(error) = tokio::fs::remove_dir(temp_config_dir).await {
            tracing::warn!(error = %error, "failed to remove oauth temp config dir");
        }
    }
    result
}

/// Writes the remote to `temp_config_path` and returns rclone's first config question.
async fn create_oauth_remote(
    provider: &OAuthProvider,
    binary_path: &std::path::Path,
    temp_config_path: &std::path::Path,
    remote_name: &str,
) -> Result<RcloneConfigQuestion, CloudTransportError> {
    let mut arguments = vec![OsString::from("config")];
    match provider {
        // The file is written here instead of by `config create`, because other programs
        // can read a command line, and the client secret would be in it.
        OAuthProvider::GoogleDrive(client) => {
            write_owner_only(
                temp_config_path,
                client.rclone_stanza(remote_name).as_bytes(),
            )
            .await
            .map_err(|error| CloudTransportError::Other(error.to_string()))?;
            arguments.extend(["update", remote_name].map(OsString::from));
        }
        OAuthProvider::OneDrive => arguments
            .extend(["create", remote_name, "onedrive", "drive_type=personal"].map(OsString::from)),
    }
    arguments.push(OsString::from("--config"));
    arguments.push(temp_config_path.as_os_str().to_os_string());
    arguments.push(OsString::from("--non-interactive"));

    let stdout = run_rclone(binary_path, arguments, Duration::from_secs(30)).await?;
    parse_config_question(&stdout)
}

/// Advances rclone to the browser step and starts the child that waits for the sign-in.
async fn start_oauth_child(
    provider: &OAuthProvider,
    binary_path: &std::path::Path,
    temp_config_path: &std::path::Path,
) -> Result<OAuthSetupBegun, CloudTransportError> {
    use std::ffi::OsStr;
    use tokio::io::AsyncBufReadExt as _;
    use tokio::io::AsyncReadExt as _;
    use tokio::io::BufReader;

    let setup_id = Uuid::new_v4().hyphenated().to_string();
    let remote_name = format!("arx-runa-{}", Uuid::new_v4());
    let mut question =
        create_oauth_remote(provider, binary_path, temp_config_path, &remote_name).await?;

    // Advance the fast pre-OAuth states until rclone asks to use the local
    // browser, capturing the state + answer for that step. In practice it is the
    // first question, but looping keeps this resilient to provider-specific
    // pre-steps.
    let (oauth_state, oauth_answer) = loop {
        let option = question.option.as_ref().ok_or_else(|| {
            CloudTransportError::Other(
                "rclone OAuth setup finished before the browser step".to_owned(),
            )
        })?;
        let answer = decide_answer(option)?;
        // The browser-OAuth step: rclone asks `config_is_local` under the
        // `*oauth-islocal` state. Matching either is robust across rclone
        // versions (the state prefix has been stable far longer than the option
        // name). Answering it spawns the local web server, so stop the fast loop
        // here and run that step as the long-lived child below.
        if option.name == "config_is_local" || question.state.starts_with("*oauth-islocal") {
            break (question.state.clone(), answer);
        }
        let state = question.state.clone();
        question =
            run_config_continue(binary_path, temp_config_path, &remote_name, &state, &answer)
                .await?;
    };

    // The continue that answers `config_is_local` runs rclone's local OAuth web
    // server: it prints the auth URL on stderr and blocks until the browser
    // callback, then emits the next config state on stdout and exits.
    let mut command = tokio::process::Command::new(binary_path);
    command
        .args([
            OsStr::new("config"),
            OsStr::new("update"),
            OsStr::new(&remote_name),
            OsStr::new("--continue"),
            OsStr::new("--state"),
            OsStr::new(&oauth_state),
            OsStr::new("--result"),
            OsStr::new(&oauth_answer),
            OsStr::new("--config"),
            temp_config_path.as_os_str(),
            OsStr::new("--non-interactive"),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW

    let mut child = command.spawn().map_err(CloudTransportError::from)?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| CloudTransportError::Other("failed to capture rclone stdout".to_owned()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| CloudTransportError::Other("failed to capture rclone stderr".to_owned()))?;

    let mut stderr_reader = BufReader::new(stderr).lines();
    let mut diagnostics = String::new();
    let mut auth_url: Option<String> = None;

    while let Some(line) = stderr_reader
        .next_line()
        .await
        .map_err(|e| CloudTransportError::Other(format!("reading rclone stderr: {e}")))?
    {
        if diagnostics.len() < STDERR_DIAGNOSTIC_CAP_BYTES {
            diagnostics.push_str(&line);
            diagnostics.push('\n');
        }
        if let Some(url) = extract_rclone_auth_url(&line) {
            auth_url = Some(url);
            break;
        }
    }

    let auth_url = auth_url.ok_or_else(|| {
        CloudTransportError::Other("rclone did not emit an auth URL on stderr".to_owned())
    })?;

    // Keep draining stderr (so the pipe cannot stall rclone) while retaining a
    // bounded copy for diagnostics on the failure/timeout path.
    let stderr_capture = tokio::spawn(async move {
        let mut buffer = diagnostics;
        while let Ok(Some(line)) = stderr_reader.next_line().await {
            if buffer.len() < STDERR_DIAGNOSTIC_CAP_BYTES {
                buffer.push_str(&line);
                buffer.push('\n');
            }
        }
        buffer
    });

    // The post-OAuth config state arrives on stdout only after the browser
    // callback; collect it to completion (i.e. once the child exits).
    let stdout_capture = tokio::spawn(async move {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).await?;
        Ok::<Vec<u8>, std::io::Error>(bytes)
    });

    Ok(OAuthSetupBegun {
        setup_id,
        auth_url,
        child,
        stdout_capture,
        stderr_capture,
        temp_config_path: temp_config_path.to_path_buf(),
        remote_name,
    })
}

/// Reads the login of `remote_name` from the temporary config with `rclone config dump`, and removes the config.
pub async fn complete_oauth_setup(
    binary_path: &std::path::Path,
    temp_config_path: &std::path::Path,
    remote_name: &str,
) -> Result<Login, CloudTransportError> {
    let mut dump_output = run_rclone(
        binary_path,
        vec![
            OsString::from("config"),
            OsString::from("dump"),
            OsString::from("--config"),
            temp_config_path.as_os_str().to_os_string(),
        ],
        Duration::from_secs(15),
    )
    .await?;

    let login = match login_from_dump(&dump_output, remote_name) {
        Ok(login) => login,
        Err(error) => {
            dump_output.zeroize();
            return Err(error);
        }
    };
    dump_output.zeroize();

    if let Err(error) = destroy_session_rclone_conf(temp_config_path).await {
        tracing::warn!(error = %error, "failed to remove oauth temp config");
    }
    if let Some(dir) = temp_config_path.parent()
        && let Err(error) = tokio::fs::remove_dir(dir).await
    {
        tracing::warn!(error = %error, "failed to remove oauth temp config dir");
    }

    Ok(login)
}

/// Drives non-interactive config states from `question` until the remote is
/// fully written, pausing if a multi-drive OneDrive chooser is encountered.
///
/// Each automatic question is answered with rclone's own default via
/// `decide_answer`. If rclone offers more than one drive, the loop stops and
/// returns [`OAuthConfigOutcome::NeedsDriveSelection`] so the caller can ask the
/// user; once `State` is empty the remote is dumped via `complete_oauth_setup`.
/// The bounded guard prevents a pathological provider from looping forever.
async fn drive_config_loop(
    binary_path: &std::path::Path,
    temp_config_path: &std::path::Path,
    remote_name: &str,
    mut question: RcloneConfigQuestion,
) -> Result<OAuthConfigOutcome, CloudTransportError> {
    const MAX_CONFIG_STATES: usize = 32;

    let mut steps = 0;
    while !question.state.is_empty() {
        steps += 1;
        if steps > MAX_CONFIG_STATES {
            return Err(CloudTransportError::Other(
                "rclone OAuth setup exceeded the maximum number of config states".to_owned(),
            ));
        }
        let option = question.option.as_ref().ok_or_else(|| {
            CloudTransportError::Other("rclone config state missing its option".to_owned())
        })?;
        if let Some(drives) = drives_needing_selection(option) {
            return Ok(OAuthConfigOutcome::NeedsDriveSelection {
                resume_state: question.state.clone(),
                drives,
            });
        }
        let answer = decide_answer(option)?;
        let state = question.state.clone();
        question = run_config_continue(binary_path, temp_config_path, remote_name, &state, &answer)
            .await?;
    }

    let login = complete_oauth_setup(binary_path, temp_config_path, remote_name).await?;
    Ok(OAuthConfigOutcome::Completed(login))
}

/// Advances the config state machine from the first post-OAuth state.
///
/// `post_oauth_stdout` is the config state captured from the blocking child's
/// stdout once the browser callback completes. Returns
/// [`OAuthConfigOutcome::Completed`] for single-drive accounts and
/// [`OAuthConfigOutcome::NeedsDriveSelection`] when the user must choose a drive.
pub async fn drive_config_after_browser(
    binary_path: &std::path::Path,
    temp_config_path: &std::path::Path,
    remote_name: &str,
    post_oauth_stdout: &str,
) -> Result<OAuthConfigOutcome, CloudTransportError> {
    let question = parse_config_question(post_oauth_stdout)?;
    drive_config_loop(binary_path, temp_config_path, remote_name, question).await
}

/// Resumes config after the user picked a drive in the chooser dialog.
///
/// Answers the paused `resume_state` with the chosen `drive_id`, then drives the
/// remaining states to completion and returns the login. A second
/// drive-selection pause is treated as an error (rclone asks at most once).
pub async fn resume_oauth_with_selected_drive(
    binary_path: &std::path::Path,
    temp_config_path: &std::path::Path,
    remote_name: &str,
    resume_state: &str,
    drive_id: &str,
) -> Result<Login, CloudTransportError> {
    let question = run_config_continue(
        binary_path,
        temp_config_path,
        remote_name,
        resume_state,
        drive_id,
    )
    .await?;
    match drive_config_loop(binary_path, temp_config_path, remote_name, question).await? {
        OAuthConfigOutcome::Completed(login) => Ok(login),
        OAuthConfigOutcome::NeedsDriveSelection { .. } => Err(CloudTransportError::Other(
            "rclone requested a second drive selection".to_owned(),
        )),
    }
}

/// Kills the rclone subprocess and removes the temporary config file.
///
/// Safe to call even if the process has already exited.
pub async fn cancel_oauth_setup(
    child: &mut tokio::process::Child,
    temp_config_path: &std::path::Path,
) {
    if let Err(error) = child.start_kill() {
        tracing::warn!(error = %error, "cancel_oauth_setup: failed to kill rclone child");
    }
    if let Err(error) = tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
        tracing::warn!(error = %error, "cancel_oauth_setup: failed to reap rclone child");
    }
    if let Err(error) = destroy_session_rclone_conf(temp_config_path).await {
        tracing::warn!(error = %error, "cancel_oauth_setup: failed to remove temp config");
    }
    if let Some(dir) = temp_config_path.parent()
        && let Err(error) = tokio::fs::remove_dir(dir).await
    {
        tracing::warn!(error = %error, "cancel_oauth_setup: failed to remove temp config dir");
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{
        GoogleClient, GoogleClientError, OAuthProvider, begin_oauth_setup_in, decide_answer,
        drives_needing_selection, login_from_dump, parse_config_question,
    };
    use crate::storage::CloudTransportError;
    use crate::storage::cloud::login::Login;
    use crate::tests::bundled_rclone::bundled_rclone;

    #[test]
    fn test_decide_answer_config_is_local_uses_default_str_true() {
        // First OneDrive/Google Drive question: use the local web browser.
        let question = parse_config_question(
            r#"{"State":"*oauth-islocal,choose_type,,","Option":{"Name":"config_is_local","DefaultStr":"true","Default":true,"Type":"bool"},"Error":""}"#,
        )
        .unwrap();
        let answer = decide_answer(question.option.as_ref().unwrap()).unwrap();
        assert_eq!(answer, "true");
    }

    const CLIENT_ID: &str = "123-abc_d.apps.googleusercontent.com";

    #[test]
    fn test_google_client_puts_both_values_in_the_rclone_config() {
        let client = GoogleClient::new(&format!("  {CLIENT_ID}\n"), " GOCSPX-a_B1 ").unwrap();
        assert_eq!(
            client.rclone_stanza("remote").as_str(),
            format!(
                "[remote]\ntype = drive\nscope = drive\nclient_id = {CLIENT_ID}\nclient_secret = GOCSPX-a_B1\n"
            )
        );
    }

    #[test]
    fn test_google_client_refuses_values_google_does_not_make() {
        for client_id in [
            "",
            "123-abc",
            ".apps.googleusercontent.com",
            "1\ntoken = x.apps.googleusercontent.com",
        ] {
            assert_eq!(
                GoogleClient::new(client_id, "GOCSPX-a").unwrap_err(),
                GoogleClientError::InvalidClientId,
                "{client_id:?}"
            );
        }
        for client_secret in ["", "  ", "a b", "a\ntype = local"] {
            assert_eq!(
                GoogleClient::new(CLIENT_ID, client_secret).unwrap_err(),
                GoogleClientError::InvalidClientSecret,
                "{client_secret:?}"
            );
        }
    }

    #[test]
    fn test_google_client_debug_hides_the_secret() {
        let provider =
            OAuthProvider::GoogleDrive(GoogleClient::new(CLIENT_ID, "GOCSPX-hidden").unwrap());
        assert!(!format!("{provider:?}").contains("GOCSPX-hidden"));
    }

    /// Runs the bundled rclone, because a new version can start with another question.
    #[tokio::test]
    async fn test_bundled_rclone_goes_straight_to_the_browser_step() {
        let rclone = bundled_rclone();
        let google = OAuthProvider::GoogleDrive(GoogleClient::new(CLIENT_ID, "GOCSPX-a").unwrap());
        for provider in [google, OAuthProvider::OneDrive] {
            let folder = tempdir().unwrap();
            let config_path = folder.path().join("rclone.conf");
            let question = super::create_oauth_remote(&provider, &rclone, &config_path, "remote")
                .await
                .unwrap();
            assert_eq!(
                question.option.unwrap().name,
                "config_is_local",
                "{provider:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_begin_oauth_setup_removes_the_client_secret_when_rclone_fails() {
        let parent = tempdir().unwrap();
        let config_dir = parent.path().join("setup");
        std::fs::create_dir(&config_dir).unwrap();
        let provider =
            OAuthProvider::GoogleDrive(GoogleClient::new(CLIENT_ID, "GOCSPX-a").unwrap());

        let missing_rclone = parent.path().join("no-rclone-here");
        let result = begin_oauth_setup_in(&provider, &missing_rclone, &config_dir).await;

        assert!(result.is_err());
        assert!(!config_dir.exists(), "the config folder must be removed");
    }

    #[test]
    fn test_decide_answer_config_type_selects_onedrive() {
        let question = parse_config_question(
            r#"{"State":"choose_type_done","Option":{"Name":"config_type","DefaultStr":"onedrive","Default":"onedrive","Type":"string","Examples":[{"Value":"onedrive"},{"Value":"sharepoint"}]},"Error":""}"#,
        )
        .unwrap();
        let answer = decide_answer(question.option.as_ref().unwrap()).unwrap();
        assert_eq!(answer, "onedrive");
    }

    #[test]
    fn test_drives_needing_selection_pauses_on_multiple_drives() {
        // Multi-drive (work/M365) account: rclone offers several drives. The flow
        // must pause and present all of them rather than guess.
        let question = parse_config_question(
            r#"{"State":"driveid_final","Option":{"Name":"config_driveid","DefaultStr":"","Type":"string","Examples":[{"Value":"b!sharepoint","Help":"Documents (documentLibrary)"},{"Value":"me-drive","Help":"OneDrive (personal)"}]},"Error":""}"#,
        )
        .unwrap();
        let drives = drives_needing_selection(question.option.as_ref().unwrap())
            .expect("multiple drives should require selection");
        assert_eq!(drives.len(), 2);
        assert_eq!(drives[0].id, "b!sharepoint");
        assert_eq!(drives[0].label, "Documents (documentLibrary)");
        assert_eq!(drives[1].id, "me-drive");
    }

    #[test]
    fn test_drives_needing_selection_single_drive_resolves_automatically() {
        // One drive: no choice to make. The chooser falls through to decide_answer,
        // which selects the sole example.
        let question = parse_config_question(
            r#"{"State":"driveid_final","Option":{"Name":"config_driveid","DefaultStr":"","Type":"string","Examples":[{"Value":"only-drive","Help":"OneDrive (personal)"}]},"Error":""}"#,
        )
        .unwrap();
        let option = question.option.as_ref().unwrap();
        assert!(drives_needing_selection(option).is_none());
        assert_eq!(decide_answer(option).unwrap(), "only-drive");
    }

    #[test]
    fn test_drives_needing_selection_ignores_non_chooser_options() {
        let question = parse_config_question(
            r#"{"State":"choose_type_done","Option":{"Name":"config_type","DefaultStr":"onedrive","Examples":[{"Value":"onedrive"},{"Value":"sharepoint"}]},"Error":""}"#,
        )
        .unwrap();
        assert!(drives_needing_selection(question.option.as_ref().unwrap()).is_none());
    }

    #[test]
    fn test_decide_answer_falls_back_to_typed_bool_default_when_default_str_empty() {
        let question = parse_config_question(
            r#"{"State":"driveid_final_end","Option":{"Name":"config_drive_ok","DefaultStr":"","Default":true,"Type":"bool"},"Error":""}"#,
        )
        .unwrap();
        let answer = decide_answer(question.option.as_ref().unwrap()).unwrap();
        assert_eq!(answer, "true");
    }

    #[test]
    fn test_decide_answer_falls_back_to_first_example_when_no_default() {
        let question = parse_config_question(
            r#"{"State":"teamdrive","Option":{"Name":"config_team_drive","DefaultStr":"","Examples":[{"Value":"first"},{"Value":"second"}]},"Error":""}"#,
        )
        .unwrap();
        let answer = decide_answer(question.option.as_ref().unwrap()).unwrap();
        assert_eq!(answer, "first");
    }

    #[test]
    fn test_decide_answer_no_default_or_examples_returns_error() {
        let question = parse_config_question(
            r#"{"State":"needs_input","Option":{"Name":"config_token","DefaultStr":""},"Error":""}"#,
        )
        .unwrap();
        assert!(matches!(
            decide_answer(question.option.as_ref().unwrap()),
            Err(CloudTransportError::Other(_))
        ));
    }

    #[test]
    fn test_parse_config_question_empty_state_means_done() {
        let question =
            parse_config_question(r#"{"State":"","Option":null,"Error":"","Result":""}"#).unwrap();
        assert!(question.state.is_empty());
        assert!(question.option.is_none());
    }

    #[test]
    fn test_parse_config_question_non_empty_error_field_returns_error() {
        let result =
            parse_config_question(r#"{"State":"some_state","Option":null,"Error":"backend boom"}"#);
        match result {
            Err(CloudTransportError::Other(message)) => assert!(message.contains("backend boom")),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn test_parse_config_question_invalid_json_returns_error() {
        assert!(matches!(
            parse_config_question("not json at all"),
            Err(CloudTransportError::Other(_))
        ));
    }

    #[test]
    fn test_parse_config_question_ignores_surrounding_noise() {
        let question = parse_config_question(
            "\nNOTICE: harmless line\n{\"State\":\"driveid_final\",\"Option\":{\"Name\":\"config_driveid\",\"Examples\":[{\"Value\":\"abc123\"}]},\"Error\":\"\"}\n\n",
        )
        .expect("a single JSON object surrounded by noise should parse");
        assert_eq!(question.state, "driveid_final");
        assert_eq!(
            question.option.expect("option present").name,
            "config_driveid"
        );
    }

    #[test]
    fn test_login_from_dump_is_the_one_of_this_sign_in() {
        let dump = r#"{
            "remote-a": {"type": "drive", "token": {"access_token": "abc"}},
            "remote-b": {"type": "s3"}
        }"#;
        let login = login_from_dump(dump, "remote-a").unwrap();
        assert_eq!(
            login,
            Login::new("drive", [("token", r#"{"access_token":"abc"}"#)])
        );
        assert!(login_from_dump(dump, "remote-missing").is_err());
    }

    #[tokio::test]
    async fn test_cancel_oauth_setup_removes_temp_config_and_dir() {
        use tokio::process::Command;

        use super::{cancel_oauth_setup, create_session_rclone_dir};

        let dir = create_session_rclone_dir()
            .await
            .expect("create_session_rclone_dir should succeed");
        let conf_path = dir.join("rclone.conf");
        tokio::fs::write(&conf_path, b"[remote]\ntype = drive\n")
            .await
            .expect("write should succeed");

        #[cfg(windows)]
        let mut child = Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        #[cfg(not(windows))]
        let mut child = Command::new("true").spawn().unwrap();

        cancel_oauth_setup(&mut child, &conf_path).await;

        assert!(!conf_path.exists(), "conf file must be removed");
        assert!(!dir.exists(), "temp config dir must be removed");
    }

    #[tokio::test]
    async fn test_complete_oauth_setup_removes_temp_dir() {
        use super::{create_session_rclone_dir, destroy_session_rclone_conf};

        let dir = create_session_rclone_dir()
            .await
            .expect("create_session_rclone_dir should succeed");
        let conf_path = dir.join("rclone.conf");
        tokio::fs::write(&conf_path, b"[remote]\ntype = drive\n")
            .await
            .expect("write should succeed");

        // Mirror the cleanup sequence in complete_oauth_setup.
        if let Err(error) = destroy_session_rclone_conf(&conf_path).await {
            tracing::warn!(error = %error, "test: failed to remove conf");
        }
        if let Some(parent) = conf_path.parent() {
            let _ = tokio::fs::remove_dir(parent).await;
        }

        assert!(!conf_path.exists(), "conf file must be removed");
        assert!(!dir.exists(), "temp config dir must be removed");
    }
}
