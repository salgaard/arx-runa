//! A program that ends with the app, also when the app crashes or is killed.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::process::{Child, ChildStderr, Command};

/// How long to wait for the end of a program that was stopped.
const END_LIMIT: Duration = Duration::from_secs(5);

/// Starts a program and stops it when nobody can write to the shell's input any more. That is when the app
/// closes it, and also when the app is gone: then the system closes it.
///
/// The shell ends as soon as the program does. If it waited for its input then, it could later stop another program
/// that has got the same number. It gives up its own output, so the app sees the end of the program.
#[cfg(unix)]
const STOP_WITH_THE_APP: &str = r#"
exec 3<&0
"$@" </dev/null 3<&- &
program=$!
exec >/dev/null 2>&1
{ read -r nothing <&3; kill -9 "$program"; } &
reader=$!
wait "$program"
kill -9 "$reader"
"#;

/// Closing it stops the program: the input of the shell on macOS and Linux.
#[cfg(unix)]
type Stopper = tokio::process::ChildStdin;
/// Closing it stops the program: a job object, which ends everything in it when its last handle is closed.
#[cfg(windows)]
type Stopper = std::os::windows::io::OwnedHandle;

/// A running program. Dropping it stops the program.
pub(crate) struct ProgramOfTheApp {
    /// The shell on macOS and Linux. Never kill it, because the program would go on.
    child: tokio::sync::Mutex<Child>,
    stopper: Mutex<Option<Stopper>>,
}

impl ProgramOfTheApp {
    /// Starts `program`, and returns what it writes to its error output.
    ///
    /// It gets no environment variable that starts with `hidden_prefix`, except those in `variables`.
    pub(crate) fn start(
        program: &Path,
        arguments: &[&str],
        hidden_prefix: &str,
        variables: &[(String, &str)],
    ) -> io::Result<(Self, ChildStderr)> {
        let mut command = command_for(program);
        command.args(arguments);
        for (name, _) in std::env::vars_os() {
            if starts_with(&name, hidden_prefix) {
                command.env_remove(name);
            }
        }
        command
            .envs(variables.iter().map(|(name, value)| (name, value)))
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let stopper = stopper_for(&mut child)?;
        let log = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("the program has no error output"))?;
        let program = Self {
            child: tokio::sync::Mutex::new(child),
            stopper: Mutex::new(Some(stopper)),
        };
        Ok((program, log))
    }

    /// Stops the program, and returns when it has ended.
    pub(crate) async fn stop(&self) {
        let stopper = self
            .stopper
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(stopper);
        let mut child = self.child.lock().await;
        if tokio::time::timeout(END_LIMIT, child.wait()).await.is_err() {
            tracing::warn!("a program that was stopped is still running");
        }
    }
}

/// Windows doesn't tell capital and small letters apart in these names.
fn starts_with(name: &OsStr, prefix: &str) -> bool {
    let name = name.to_string_lossy().to_uppercase();
    name.starts_with(prefix)
}

#[cfg(unix)]
fn command_for(program: &Path) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", STOP_WITH_THE_APP, "sh"])
        .arg(program)
        .stdin(Stdio::piped());
    command
}

#[cfg(windows)]
fn command_for(program: &Path) -> Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(program);
    // Until the job object takes over.
    command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

#[cfg(unix)]
fn stopper_for(child: &mut Child) -> io::Result<Stopper> {
    let input = child.stdin.take();
    input.ok_or_else(|| io::Error::other("the shell has no input"))
}

#[cfg(windows)]
fn stopper_for(child: &mut Child) -> io::Result<Stopper> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows::core::PCWSTR;

    let process = child
        .raw_handle()
        .ok_or_else(|| io::Error::other("the program has already ended"))?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: The job object is new, and `job` becomes its only owner at once. `limits` has the type that belongs
    // to `JobObjectExtendedLimitInformation`, and lives until the call returns. `process` stays valid as long as
    // `child`, which is borrowed here.
    unsafe {
        let job_handle = CreateJobObjectW(None, PCWSTR::null())?;
        let job = OwnedHandle::from_raw_handle(job_handle.0);
        SetInformationJobObject(
            job_handle,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(job_handle, HANDLE(process))?;
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::AsyncReadExt;

    use super::ProgramOfTheApp;
    use crate::tests::bundled_rclone::bundled_rclone;

    /// The log only ends when no process has it open any more, so this also sees a program that goes on without
    /// the shell.
    #[tokio::test]
    async fn test_program_ends_when_it_is_stopped_or_dropped() {
        for is_dropped in [false, true] {
            let arguments = ["rcd", "--rc-no-auth", "--rc-addr", "127.0.0.1:0"];
            let (program, mut log) =
                ProgramOfTheApp::start(&bundled_rclone(), &arguments, "RCLONE_", &[]).unwrap();
            let mut first_byte = [0u8];
            log.read_exact(&mut first_byte).await.unwrap();

            if is_dropped {
                drop(program);
            } else {
                program.stop().await;
            }

            let mut rest = Vec::new();
            let end = log.read_to_end(&mut rest);
            let ended = tokio::time::timeout(Duration::from_secs(30), end).await;
            assert!(ended.is_ok(), "dropped: {is_dropped}");
        }
    }

    /// Otherwise the shell on macOS and Linux would wait, and much later stop whatever program has the old number
    /// then.
    #[tokio::test]
    async fn test_nothing_waits_for_a_program_that_has_ended_by_itself() {
        let (program, _log) =
            ProgramOfTheApp::start(&bundled_rclone(), &["version"], "RCLONE_", &[]).unwrap();
        let mut child = program.child.lock().await;
        let ended = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
        assert!(ended.is_ok());
    }

    #[tokio::test]
    async fn test_missing_program_is_an_error_or_ends_at_once() {
        let missing = std::path::Path::new("no-program-here");
        // The shell exists, so on macOS and Linux only the log says that something is wrong.
        if let Ok((_program, mut log)) = ProgramOfTheApp::start(missing, &[], "RCLONE_", &[]) {
            let mut text = String::new();
            let end = log.read_to_string(&mut text);
            let ended = tokio::time::timeout(Duration::from_secs(30), end).await;
            assert!(ended.is_ok());
        }
    }
}
