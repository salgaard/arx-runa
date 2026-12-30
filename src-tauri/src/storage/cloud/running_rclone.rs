//! An rclone that runs in the background and has one login, only in memory.
//!
//! It is `rclone rcd`, which takes commands over a local port. See Decision-015.

use std::future::ready;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use super::CloudTransportError;
use super::login::Login;
use super::movement::while_it_moves;
use super::pause::{LastPause, Pause, follow_pauses};
use super::rclone_error::error_from;
use crate::platform::program_of_the_app::ProgramOfTheApp;

/// How long rclone may take until it listens. It normally needs a third of a second, but a virus scanner can
/// look at it first.
const START_LIMIT: Duration = Duration::from_secs(60);

/// Enough for every login, so that no copy of a part of it stays in memory when the text grows.
const LARGEST_LOGIN_BYTES: usize = 32 * 1024;

const USER: &str = "arx-runa";

/// rclone's name for the storage, from its top folder on.
const STORAGE: &str = "storage";
/// rclone's name for the vault's own folder in the storage. A download has its place in a web address, and there
/// a folder with `]` in its name would end too early. With a name for it, the folder isn't in the address.
const FOLDER: &str = "folder";
/// rclone's name for this computer.
const COMPUTER: &str = "computer";

/// One running rclone. Dropping it stops it.
pub(super) struct RunningRclone {
    program: ProgramOfTheApp,
    address: String,
    password: Zeroizing<String>,
    client: reqwest::Client,
    /// Ends when rclone does.
    log: JoinHandle<()>,
    last_pause: LastPause,
    /// How many commands there were. Each one gets its number as a name, to ask how much it has moved.
    commands: AtomicU64,
    on_sign: Arc<OnSign>,
}

/// Is called whenever something moves, or the cloud asks for a pause.
pub(super) type OnSign = dyn Fn() + Send + Sync;

impl RunningRclone {
    /// Starts rclone and gives it the login. `folder` is the vault's own folder in the storage. `on_pause`
    /// gets each pause that the cloud asks for, and `None` when it is over. `on_sign` is called as long as something
    /// happens.
    pub(super) async fn start(
        binary_path: &Path,
        login: &Login,
        folder: &str,
        on_pause: impl Fn(Option<Pause>) + Send + 'static,
        on_sign: Arc<OnSign>,
    ) -> Result<Self, CloudTransportError> {
        let password = Zeroizing::new(hex::encode(rand::random::<[u8; 32]>()));
        let arguments = [
            "rcd",
            // Only in memory.
            "--config",
            "",
            "--rc-addr",
            "127.0.0.1:0",
            "--rc-serve",
            // Otherwise a transfer that takes longer than an hour gives an error, although it works.
            "--rc-server-write-timeout",
            "0",
            "--contimeout",
            "30s",
            // Longer than `while_it_moves` waits. If rclone began again itself, that would look like movement.
            "--timeout",
            "10m",
            // The line with the port has this level.
            "--log-level",
            "NOTICE",
        ];
        // Not on the command line, because other users of the computer can read that. The user's own settings for
        // rclone are left out: they could write the log in a file, and the login can be in it.
        let mut variables = vec![
            ("RCLONE_RC_USER".to_owned(), USER),
            ("RCLONE_RC_PASS".to_owned(), &*password),
        ];
        // `config/create` leaves these out without an error, such as the `config_file` of Oracle.
        let left_out = login.iter().filter(|(name, _)| name.starts_with("config_"));
        variables.extend(left_out.map(|(name, value)| {
            let name = format!("RCLONE_CONFIG_{STORAGE}_{name}").to_uppercase();
            (name, value)
        }));
        let (program, log) =
            ProgramOfTheApp::start(binary_path, &arguments, "RCLONE_", &variables)?;
        let mut log = BufReader::new(log);
        let port = tokio::time::timeout(START_LIMIT, read_port(&mut log))
            .await
            .unwrap_or(None)
            .ok_or_else(|| CloudTransportError::Other("rclone doesn't start".to_owned()))?;
        let client = reqwest::Client::builder()
            // The port is on this computer, so no proxy may get the login.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            // rclone closes a connection that waits for long, and the next command would fail.
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|error| CloudTransportError::Other(error.to_string()))?;
        let last_pause = LastPause::default();
        let rclone = Self {
            program,
            address: format!("http://127.0.0.1:{port}"),
            password,
            client,
            // It must also be read because rclone would stop at a full pipe.
            log: tokio::spawn(follow_pauses(log, last_pause.clone(), on_pause)),
            last_pause,
            commands: AtomicU64::new(0),
            on_sign,
        };

        rclone.add_storage(STORAGE, login).await?;
        let folder = Login::new("alias", [("remote", &format!("{STORAGE}:{folder}"))]);
        rclone.add_storage(FOLDER, &folder).await?;
        rclone.add_storage(COMPUTER, &Login::for_folder()).await?;
        // Only the detailed log names the pauses. Not from the start, because it would have the login in it.
        let detailed_log = json!({ "main": { "LogLevel": "DEBUG" } });
        rclone.send("options/set", &detailed_log).await?;
        Ok(rclone)
    }

    /// Gives rclone the settings of a storage.
    async fn add_storage(&self, name: &str, login: &Login) -> Result<(), CloudTransportError> {
        #[derive(Serialize)]
        struct NewStorage<'a> {
            name: &'a str,
            // `config/create` also runs the setup of the storage, and that can sign in again and change the login:
            // iCloud Drive would ask for a new code each time. A folder has no setup, and the real type replaces its
            // type as one of the settings.
            #[serde(rename = "type")]
            storage_type: &'static str,
            parameters: &'a Login,
            opt: Value,
        }
        let input = NewStorage {
            name,
            storage_type: "local",
            parameters: login,
            // Without questions, and with passwords as they are in a config.
            opt: json!({ "nonInteractive": true, "noObscure": true }),
        };
        self.send("config/create", &input).await.map(drop)
    }

    /// Returns a setting of the login as it is now. rclone renews some of them.
    pub(super) async fn login_setting(
        &self,
        name: &str,
    ) -> Result<Option<Zeroizing<String>>, CloudTransportError> {
        let login = self.send("config/get", &json!({ "name": STORAGE })).await?;
        let login: Login = serde_json::from_slice(&login)
            .map_err(|_| CloudTransportError::Other("rclone gives another login".to_owned()))?;
        Ok(login
            .get(name)
            .map(|value| Zeroizing::new(value.to_owned())))
    }

    /// Runs one of rclone's commands and waits for its answer, as long as something moves. When this is dropped,
    /// rclone stops the command.
    pub(super) async fn call(
        &self,
        command: &str,
        mut input: Value,
    ) -> Result<Value, CloudTransportError> {
        let number = self.commands.fetch_add(1, Ordering::Relaxed);
        let group = format!("arx-runa-{number}");
        input["_group"] = json!(group);
        let answer = self.while_it_moves(self.send(command, &input), || self.moved_by(&group));
        serde_json::from_slice(&answer.await?)
            .map_err(|_| CloudTransportError::Other("rclone gives another answer".to_owned()))
    }

    /// Returns how many bytes and list entries a command has moved until now.
    async fn moved_by(&self, group: &str) -> Option<(u64, u64)> {
        #[derive(Deserialize)]
        struct Moved {
            bytes: u64,
            listed: u64,
        }
        // Without an answer, `None` counts as standing still. If rclone is gone, the command itself ends.
        let input = json!({ "group": group });
        let moved = self.send("core/stats", &input).await.ok()?;
        let moved: Moved = serde_json::from_slice(&moved).ok()?;
        Some((moved.bytes, moved.listed))
    }

    /// Waits for `work` as long as something moves, or the cloud wants the app to wait.
    async fn while_it_moves<T, Look: Future<Output: PartialEq>>(
        &self,
        work: impl Future<Output = Result<T, CloudTransportError>>,
        moved: impl Fn() -> Look,
    ) -> Result<T, CloudTransportError> {
        let is_pausing = || self.last_pause.is_going_on();
        while_it_moves(work, moved, is_pausing, &*self.on_sign).await
    }

    async fn send(
        &self,
        command: &str,
        input: &impl Serialize,
    ) -> Result<bytes::Bytes, CloudTransportError> {
        // Wiped after it was sent, because the input can be the login.
        let mut body = Zeroizing::new(Vec::with_capacity(LARGEST_LOGIN_BYTES));
        serde_json::to_writer(&mut *body, input)
            .map_err(|error| CloudTransportError::Other(error.to_string()))?;
        let answer = self
            .client
            .post(format!("{}/{command}", self.address))
            .basic_auth(USER, Some(self.password.as_str()))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes::Bytes::from_owner(body))
            .send()
            .await
            .map_err(|_| CloudTransportError::RcloneGone)?;
        let status = answer.status();
        let body = answer.bytes().await.map_err(interrupted)?;
        if !status.is_success() {
            return Err(error_from_answer(status, &body));
        }
        Ok(body)
    }

    /// Starts to read a file from the vault's folder in the storage.
    pub(super) async fn read(
        &self,
        remote_path: &str,
    ) -> Result<reqwest::Response, CloudTransportError> {
        // The address has "[folder:]", with the brackets written as an address allows it.
        let request = self
            .client
            .get(format!("{}/%5B{FOLDER}:%5D/{remote_path}", self.address));
        let answer = request
            .basic_auth(USER, Some(self.password.as_str()))
            .send();
        let answer = async { answer.await.map_err(|_| CloudTransportError::RcloneGone) };
        let answer = self.while_it_moves(answer, || ready(())).await?;
        let status = answer.status();
        if status.is_success() {
            return Ok(answer);
        }
        let body = answer.bytes().await.map_err(interrupted)?;
        Err(error_from_answer(status, &body))
    }

    /// Returns the next part of a download that [`Self::read`] has started, or `None` at its end. Each part is
    /// movement.
    pub(super) async fn next_part(
        &self,
        answer: &mut reqwest::Response,
    ) -> Result<Option<impl AsRef<[u8]> + use<>>, CloudTransportError> {
        let part = async { answer.chunk().await.map_err(interrupted) };
        self.while_it_moves(part, || ready(())).await
    }

    /// Returns whether rclone has ended by itself.
    pub(super) fn is_gone(&self) -> bool {
        self.log.is_finished()
    }

    /// Stops rclone, and returns when it has ended.
    pub(super) async fn stop(&self) {
        self.program.stop().await;
    }

    #[cfg(test)]
    pub(super) fn address(&self) -> &str {
        &self.address
    }
}

/// How rclone writes the place of something in the storage. `folder` starts at its top folder.
pub(super) fn in_storage(folder: &str) -> String {
    format!("{STORAGE}:{folder}")
}

/// Like [`in_storage`], but with other settings for one command, such as `use_trash=false`.
pub(super) fn in_storage_with(options: Option<&str>, folder: &str) -> String {
    match options {
        Some(options) => format!("{STORAGE},{options}:{folder}"),
        None => in_storage(folder),
    }
}

/// How rclone writes a folder on this computer.
pub(super) fn on_this_computer(folder: &Path) -> Result<String, CloudTransportError> {
    let folder = folder
        .to_str()
        .ok_or_else(|| CloudTransportError::Other("the path isn't valid text".to_owned()))?;
    Ok(format!("{COMPUTER}:{folder}"))
}

/// The answer has begun, but didn't end.
fn interrupted(_: reqwest::Error) -> CloudTransportError {
    CloudTransportError::Unreachable {
        message: "the transfer was interrupted".to_owned(),
    }
}

/// Reads rclone's log until it says where it listens. `None` if it ends before that.
///
/// Its lines can have text of a server in another encoding than UTF-8, and that must not end the reading.
async fn read_port(log: &mut (impl AsyncBufRead + Unpin)) -> Option<u16> {
    let mut line = Vec::new();
    while log
        .read_until(b'\n', &mut line)
        .await
        .is_ok_and(|size| size > 0)
    {
        let text = String::from_utf8_lossy(&line);
        if let Some((_, rest)) = text.split_once("http://127.0.0.1:") {
            return rest.trim_end().trim_end_matches('/').parse().ok();
        }
        line.clear();
    }
    None
}

/// Reads an error of rclone. Only its text is used: the answer also has the input of the command, and that can be
/// the login.
fn error_from_answer(status: StatusCode, body: &[u8]) -> CloudTransportError {
    // rclone passes on what a server says, also in another encoding than UTF-8.
    let body = String::from_utf8_lossy(body);
    let answer: Value = serde_json::from_str(&body).unwrap_or_default();
    match answer["error"].as_str() {
        Some(_) if status == StatusCode::NOT_FOUND => CloudTransportError::NotFound,
        Some(text) => error_from(text),
        // Such as a file that rclone has found, and can't read any more. On B2, another device can have replaced
        // it in between. It isn't missing: a sync could then take the storage for an empty one.
        None if !body.trim_start().starts_with('{') => error_from(&body),
        None => error_from("rclone gives an error that can't be read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::bundled_rclone::bundled_rclone;
    use crate::tests::imitated_onedrive::ImitatedOneDrive;

    async fn start_with(login: &Login) -> RunningRclone {
        RunningRclone::start(&bundled_rclone(), login, "", |_| {}, Arc::new(|| {}))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn test_other_programs_need_the_password() {
        let rclone = start_with(&Login::for_folder()).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for password in [None, Some("wrong")] {
            for path in ["config/dump", "%5Bcomputer:%5D/"] {
                let request = client.post(format!("{}/{path}", rclone.address));
                let request = match password {
                    Some(password) => request.basic_auth(USER, Some(password)),
                    None => request,
                };
                let status = request.send().await.unwrap().status();
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} with {password:?}");
            }
        }
    }

    /// The setup of these would ask something, sign in or replace a setting. The login must stay as it is.
    #[tokio::test]
    async fn test_every_login_reaches_rclone_unchanged_and_without_a_setup() {
        let token = r#"{"access_token":"a","token_type":"Bearer"}"#;
        for login in [
            Login::new("seafile", [("url", "http://127.0.0.1:1/"), ("user", "me")]),
            Login::new("iclouddrive", [("cookies", "c"), ("trust_token", "t")]),
            Login::new("zoho", [("token", token), ("region", "eu")]),
            Login::new(
                "webdav",
                [("user", "%(type)s \"a\" 'b' `c` #;æ"), ("pass", "=")],
            ),
        ] {
            let started = std::time::Instant::now();
            let rclone = start_with(&login).await;
            for (name, value) in login.iter() {
                let kept = rclone.login_setting(name).await.unwrap();
                assert_eq!(kept.as_deref().map(String::as_str), Some(value));
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{login:?}");
        }
    }

    /// `config/create` leaves out some settings without an error. A new version of rclone could leave out others.
    #[tokio::test]
    async fn test_only_settings_that_begin_with_config_need_the_environment() {
        let rclone = start_with(&Login::for_folder()).await;
        let answer = rclone.call("config/providers", json!({})).await.unwrap();
        for provider in answer["providers"].as_array().unwrap() {
            let storage_type = provider["Prefix"].as_str().unwrap();
            let options = provider["Options"].as_array().unwrap().iter();
            let names: Vec<_> = options
                .map(|option| option["Name"].as_str().unwrap())
                .collect();
            let settings = names.iter().map(|name| (*name, format!("a {name}")));
            let mut settings: std::collections::BTreeMap<_, _> = settings.collect();
            settings.insert("type", storage_type.to_owned());
            let login = serde_json::from_value(json!(settings)).unwrap();

            rclone.add_storage(STORAGE, &login).await.unwrap();
            let kept = rclone.send("config/get", &json!({ "name": STORAGE })).await;
            let kept: Login = serde_json::from_slice(&kept.unwrap()).unwrap();

            let is_kept = |name: &str| kept.get(name).is_some();
            let left_out: Vec<_> = names.into_iter().filter(|name| !is_kept(name)).collect();
            assert!(
                left_out.iter().all(|name| name.starts_with("config_")),
                "{storage_type} loses {left_out:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_settings_that_begin_with_config_reach_rclone() {
        let directory = tempfile::tempdir().unwrap();
        let config_file = directory.path().join("config");
        std::fs::write(&config_file, "[DEFAULT]\ntenancy = a\n").unwrap();
        let mut errors = Vec::new();
        for file in [&directory.path().join("missing"), &config_file] {
            let login = Login::new(
                "oos",
                [
                    ("provider", "user_principal_auth"),
                    ("namespace", "n"),
                    ("region", "r"),
                    ("config_file", file.to_str().unwrap()),
                ],
            );
            let rclone = start_with(&login).await;
            let list = json!({ "fs": in_storage("bucket"), "remote": "" });
            errors.push(format!("{:?}", rclone.call("operations/list", list).await));
        }
        // With the file, it only misses what isn't in there.
        assert!(errors[0].contains("tenancy"), "{errors:?}");
        assert!(!errors[1].contains("tenancy"), "{errors:?}");
    }

    /// The watch goes by these numbers, so they must be those of rclone.
    #[tokio::test]
    async fn test_rclone_says_what_a_command_has_moved() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("a"), [7; 1000]).unwrap();
        let rclone = start_with(&Login::for_folder()).await;
        let folder = on_this_computer(directory.path()).unwrap();
        let copy = json!({
            "srcFs": folder, "srcRemote": "a", "dstFs": folder, "dstRemote": "b", "_group": "copy",
        });
        rclone.send("operations/copyfile", &copy).await.unwrap();
        assert_eq!(rclone.moved_by("copy").await, Some((1000, 0)));
        let list = json!({ "fs": folder, "remote": "", "_group": "list" });
        rclone.send("operations/list", &list).await.unwrap();
        assert_eq!(rclone.moved_by("list").await, Some((0, 2)));
    }

    /// The app goes by two lines of rclone's log, and a new version could write them in another way.
    #[tokio::test]
    async fn test_rclone_says_when_the_cloud_asks_for_a_pause_and_when_it_is_over() {
        let cloud = ImitatedOneDrive::start();
        let (sender, mut pauses) = tokio::sync::mpsc::unbounded_channel();
        let on_pause = move |pause| sender.send(pause).unwrap();
        let (binary_path, login) = (bundled_rclone(), cloud.login());
        let start = RunningRclone::start(&binary_path, &login, "", on_pause, Arc::new(|| {}));
        let rclone = start.await.unwrap();
        cloud.ask_for_pause(Duration::from_secs(6));
        let input = json!({ "fs": in_storage("vault"), "remote": "a.blob" });
        let started = tokio::time::Instant::now();

        rclone.call("operations/deletefile", input).await.unwrap();

        assert_eq!(cloud.deleted(), ["a.blob"]);
        let mut next = async || {
            let told = tokio::time::timeout(Duration::from_secs(60), pauses.recv()).await;
            told.expect("rclone's log must name the pause").unwrap()
        };
        let Some(Pause::Asked { until }) = next().await else {
            panic!("the first thing must be the pause");
        };
        assert!((6..=60).contains(&until.duration_since(started).as_secs()));
        assert_eq!(next().await, None);
        // Not only because nothing more happened, which takes half a minute.
        assert!(!rclone.last_pause.is_going_on());
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[tokio::test]
    async fn test_unknown_storage_is_refused_without_showing_the_login() {
        let login = Login::new("no-such-storage", [("password", "hidden-secret")]);
        let rclone = start_with(&login).await;
        let input = json!({ "fs": in_storage(""), "remote": "" });
        let error = rclone.call("operations/list", input).await.unwrap_err();
        assert!(matches!(error, CloudTransportError::RcloneFailed { .. }));
        assert!(!format!("{error:?}").contains("hidden-secret"), "{error:?}");
    }

    #[test]
    fn test_errors_of_rclone_are_told_apart() {
        let answer = |text: &str| json!({ "error": text, "input": { "token": "s" } }).to_string();
        let missing = error_from_answer(StatusCode::NOT_FOUND, answer("not found").as_bytes());
        assert!(matches!(missing, CloudTransportError::NotFound));
        // rclone has found it, but another device has removed it since.
        let replaced = error_from_answer(StatusCode::NOT_FOUND, b"Couldn't open file");
        assert!(matches!(replaced, CloudTransportError::RcloneFailed { .. }));
    }

    /// A German server says "für" in Latin-1. The input has the login.
    #[tokio::test]
    async fn test_text_that_is_not_utf_8_neither_shows_the_input_nor_ends_the_log() {
        for (body, expected) in [
            (
                &b"{ \"error\": \"f\xfcr\", \"input\": \"hidden\" }"[..],
                "f\u{fffd}r",
            ),
            (b"{ \"input\": \"hidden\", \"error\": ", "can't be read"),
        ] {
            match error_from_answer(StatusCode::INTERNAL_SERVER_ERROR, body) {
                CloudTransportError::RcloneFailed { message } => {
                    assert!(message.contains(expected), "{message}");
                    assert!(!message.contains("hidden"), "{message}");
                }
                other => panic!("{other:?}"),
            }
        }
        let mut log = &b"f\xfcr\nServing on http://127.0.0.1:5572/\r\n"[..];
        assert_eq!(read_port(&mut log).await, Some(5572));
    }
}
