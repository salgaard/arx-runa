//! Trial for issue 138: does rclone end with the app, also after a crash?
//!
//! `trial <rclone>` starts itself again as "the app", which starts several rclones at the same moment,
//! each with a slow copy. Then it ends the app in different ways, and looks if every rclone is gone
//! within five seconds. The last line says if the design works on this system.

use std::path::Path;
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const LIMIT: Duration = Duration::from_secs(5);
const CONNECTIONS: usize = 8;

// ---------------------------------------------------------------------------
// What the app would do (rule C4 of Decision-015)
// ---------------------------------------------------------------------------

/// Starts rclone and stops it when nobody can write to its input any more. That is when the app closes
/// it, and also when the app is gone: then the system closes it.
///
/// It gives up its own output, so the app still sees it when rclone ends by itself.
#[cfg(unix)]
const STOP_WITH_THE_APP: &str = r#"
"$@" </dev/null &
rclone=$!
exec >/dev/null 2>&1
read -r nothing
kill -9 "$rclone"
wait "$rclone"
"#;

/// Dropping it stops rclone.
struct Connection {
    /// The shell on macOS and Linux, and rclone itself on Windows.
    child: Child,
    port: u16,
    #[cfg(unix)]
    _stops_rclone: Option<ChildStdin>,
    #[cfg(windows)]
    _stops_rclone: Option<std::os::windows::io::OwnedHandle>,
}

#[cfg(unix)]
fn start(rclone: &str, arguments: &[&str], protected: bool) -> (Child, Option<ChildStdin>) {
    let mut command = if protected {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", STOP_WITH_THE_APP, "sh", rclone]);
        command
    } else {
        Command::new(rclone)
    };
    let input = if protected {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = command
        .args(arguments)
        .env("RCLONE_RC_USER", "trial")
        .env("RCLONE_RC_PASS", "trial")
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take();
    (child, stdin)
}

#[cfg(windows)]
fn start(
    rclone: &str,
    arguments: &[&str],
    protected: bool,
) -> (Child, Option<std::os::windows::io::OwnedHandle>) {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;
    use windows::core::PCWSTR;

    let child = Command::new(rclone)
        .args(arguments)
        .env("RCLONE_RC_USER", "trial")
        .env("RCLONE_RC_PASS", "trial")
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !protected {
        return (child, None);
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let job = unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).unwrap();
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const _,
            size_of_val(&limits) as u32,
        )
        .unwrap();
        AssignProcessToJobObject(job, HANDLE(child.raw_handle().unwrap())).unwrap();
        OwnedHandle::from_raw_handle(job.0)
    };
    (child, Some(job))
}

impl Connection {
    async fn open(
        rclone: String,
        folder: String,
        marker: String,
        index: usize,
        protected: bool,
    ) -> Self {
        let arguments = [
            "rcd",
            "--config",
            "",
            "--rc-addr",
            "127.0.0.1:0",
            "--bwlimit",
            "1M",
            "--user-agent",
            &marker,
        ];
        let (mut child, stops_rclone) = start(&rclone, &arguments, protected);
        let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
        let port = loop {
            let line = log
                .next_line()
                .await
                .unwrap()
                .expect("rclone ended at the start");
            if let Some((_, rest)) = line.split_once("http://127.0.0.1:") {
                break rest.trim_end_matches('/').parse().unwrap();
            }
        };
        tokio::spawn(async move { while let Ok(Some(_)) = log.next_line().await {} });
        let connection = Self {
            child,
            port,
            _stops_rclone: stops_rclone,
        };
        let copy = format!(
            r#"{{"_async":true,"srcFs":"{folder}","srcRemote":"source","dstFs":"{folder}","dstRemote":"copy-{index}"}}"#
        );
        let answer = connection.call("operations/copyfile", &copy).await;
        assert!(answer.contains("jobid"), "{answer}");
        connection
    }

    async fn call(&self, command: &str, input: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
            .await
            .unwrap();
        let request = format!(
            "POST /{command} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: Basic dHJpYWw6dHJpYWw=\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{input}",
            input.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        answer
    }

    async fn rclone_pid(&self) -> u32 {
        let answer = self.call("core/pid", "{}").await;
        let (_, rest) = answer.split_once("\"pid\":").unwrap();
        rest.chars()
            .skip_while(|c| *c == ' ')
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap()
    }
}

/// The app: opens the connections at the same moment, prints their process IDs, and does what it is told.
async fn run_app(rclone: String, folder: String, marker: String, protected: bool) {
    let tasks: Vec<_> = (0..CONNECTIONS)
        .map(|index| {
            tokio::spawn(Connection::open(
                rclone.clone(),
                folder.clone(),
                marker.clone(),
                index,
                protected,
            ))
        })
        .collect();
    let mut connections = Vec::new();
    for task in tasks {
        connections.push(task.await.unwrap());
    }
    for connection in &connections {
        println!(
            "{} {}",
            connection.rclone_pid().await,
            connection.child.id().unwrap()
        );
    }
    println!("ready");
    let mut commands = BufReader::new(tokio::io::stdin()).lines();
    while let Some(command) = commands.next_line().await.unwrap() {
        match command.as_str() {
            "exit" => std::process::exit(0),
            "crash" => std::process::abort(),
            "drop half" => drop(connections.drain(..CONNECTIONS / 2)),
            "check" => {
                for connection in &connections {
                    connection.rclone_pid().await;
                }
                println!("{} work", connections.len());
            }
            other => panic!("unknown command {other}"),
        }
    }
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// A process that is looked at. It can't be mixed up with a later one that gets the same ID.
#[cfg(windows)]
struct Process(windows::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl Process {
    fn new(pid: u32) -> Self {
        use windows::Win32::System::Threading::*;
        Self(unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) }.unwrap())
    }
    fn is_running(&self) -> bool {
        use windows::Win32::{Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject};
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
    }
    fn stop(&self) {
        let _ = unsafe { windows::Win32::System::Threading::TerminateProcess(self.0, 1) };
    }
}
#[cfg(unix)]
struct Process(u32);
#[cfg(unix)]
impl Process {
    fn new(pid: u32) -> Self {
        Self(pid)
    }
    fn is_running(&self) -> bool {
        unsafe { libc::kill(self.0 as i32, 0) == 0 }
    }
    fn stop(&self) {
        unsafe { libc::kill(self.0 as i32, libc::SIGKILL) };
    }
}

struct App {
    process: Child,
    commands: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    rclones: Vec<Process>,
    /// The shells on macOS and Linux, and the rclones again on Windows.
    children: Vec<Process>,
}

fn spawn_app(rclone: &str, folder: &Path, marker: &str, protected: bool) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args([
            rclone,
            folder.to_str().unwrap(),
            marker,
            if protected { "protected" } else { "plain" },
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

impl App {
    async fn start(rclone: &str, folder: &Path, marker: &str, protected: bool) -> Self {
        let mut process = spawn_app(rclone, folder, marker, protected);
        let commands = process.stdin.take().unwrap();
        let mut output = BufReader::new(process.stdout.take().unwrap()).lines();
        let (mut rclones, mut children) = (Vec::new(), Vec::new());
        loop {
            let line = output
                .next_line()
                .await
                .unwrap()
                .expect("the app ended at the start");
            let Some((rclone, child)) = line.split_once(' ') else {
                break;
            };
            rclones.push(Process::new(rclone.parse().unwrap()));
            children.push(Process::new(child.parse().unwrap()));
        }
        assert_eq!(rclones.len(), CONNECTIONS);
        assert!(rclones.iter().all(Process::is_running));
        Self {
            process,
            commands,
            output,
            rclones,
            children,
        }
    }
    async fn tell(&mut self, command: &str) {
        self.commands
            .write_all(format!("{command}\n").as_bytes())
            .await
            .unwrap();
    }
}

/// How long it takes until none of them runs, or how many still run after the limit.
async fn until_gone(processes: &[Process]) -> Result<Duration, usize> {
    let started = Instant::now();
    loop {
        let running = processes
            .iter()
            .filter(|process| process.is_running())
            .count();
        match running {
            0 => return Ok(started.elapsed()),
            _ if started.elapsed() > LIMIT => return Err(running),
            _ => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

/// The process IDs of all rclones that were started with this marker.
async fn find(marker: &str) -> Vec<u32> {
    let output = if cfg!(windows) {
        let script = format!(
            "Get-CimInstance Win32_Process -Filter \"Name like 'rclone%' and CommandLine like '%{marker}%'\" | ForEach-Object ProcessId"
        );
        Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .await
    } else {
        // Only rclone itself: the shell and awk have the marker in their command too.
        let script = format!(
            "ps -axww -o pid=,command= | awk '$1 ~ /^[0-9]+$/ && $2 ~ /rclone-/ && /{marker}/ {{print $1}}'"
        );
        Command::new("/bin/sh").args(["-c", &script]).output().await
    };
    let output = String::from_utf8(output.unwrap().stdout).unwrap();
    output
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect()
}

struct Report {
    is_ok: bool,
}
impl Report {
    fn add(&mut self, name: &str, result: Result<Duration, usize>) {
        match result {
            Ok(time) => println!("ok    {name}: all gone after {} ms", time.as_millis()),
            Err(left) => println!("WRONG {name}: {left} still run after {} s", LIMIT.as_secs()),
        }
        self.is_ok &= result.is_ok();
    }
}

async fn run_test(rclone: &str) -> bool {
    let folder = std::env::temp_dir().join(format!("trial-138-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    // 100 MB at 1 MB each second: the copy still runs when the app ends.
    std::fs::write(folder.join("source"), vec![7; 100 << 20]).unwrap();
    // With "/" on Windows too, because the path goes into JSON.
    let folder_text = folder.to_str().unwrap().replace('\\', "/");
    let folder = Path::new(&folder_text);
    let marker = format!("trial138x{}", std::process::id());
    let mut report = Report { is_ok: true };

    // Without protection, rclone must go on. Otherwise this test proves nothing.
    let mut app = App::start(rclone, folder, &marker, false).await;
    app.process.kill().await.unwrap();
    tokio::time::sleep(LIMIT).await;
    let left = app
        .rclones
        .iter()
        .filter(|process| process.is_running())
        .count();
    println!(
        "{} control, app killed without protection: {left} of {CONNECTIONS} still run",
        if left == CONNECTIONS {
            "ok   "
        } else {
            "WRONG"
        }
    );
    report.is_ok &= left == CONNECTIONS;
    app.rclones.iter().for_each(Process::stop);

    for round in 1..=3 {
        let mut app = App::start(rclone, folder, &marker, true).await;
        app.process.kill().await.unwrap();
        report.add(
            &format!("app killed, round {round}, rclone"),
            until_gone(&app.rclones).await,
        );
        report.add(
            &format!("app killed, round {round}, what started it"),
            until_gone(&app.children).await,
        );
    }

    for command in ["exit", "crash"] {
        let mut app = App::start(rclone, folder, &marker, true).await;
        app.tell(command).await;
        report.add(
            &format!("app ends with \"{command}\""),
            until_gone(&app.rclones).await,
        );
    }

    for round in 1..=3 {
        let mut app = App::start(rclone, folder, &marker, true).await;
        app.tell("drop half").await;
        let kept = app.rclones.split_off(CONNECTIONS / 2);
        report.add(
            &format!("half of them dropped, round {round}"),
            until_gone(&app.rclones).await,
        );
        app.tell("check").await;
        let answer = app.output.next_line().await.unwrap().unwrap();
        println!("      the others: {answer}");
        report.is_ok &= answer == format!("{} work", CONNECTIONS / 2);
        app.process.kill().await.unwrap();
        report.add("      then the app killed", until_gone(&kept).await);
    }

    // The app is killed while it starts them, so nobody knows their process IDs.
    let start_marker = format!("{marker}start");
    for delay in (0..600).step_by(40) {
        let mut process = spawn_app(rclone, folder, &start_marker, true);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        process.kill().await.unwrap();
    }
    tokio::time::sleep(LIMIT).await;
    let left = find(&start_marker).await;
    println!(
        "{} app killed 15 times during the start: {} rclones left",
        if left.is_empty() { "ok   " } else { "WRONG" },
        left.len()
    );
    report.is_ok &= left.is_empty();
    left.iter().for_each(|pid| Process::new(*pid).stop());

    // Only for information: what if somebody kills the shell and not the app?
    if cfg!(unix) {
        let mut app = App::start(rclone, folder, &marker, true).await;
        app.children.iter().for_each(Process::stop);
        app.process.kill().await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let left = app
            .rclones
            .iter()
            .filter(|process| process.is_running())
            .count();
        println!(
            "info  the shells killed, and then the app: {left} of {CONNECTIONS} rclones still run"
        );
        app.rclones.iter().for_each(Process::stop);
    }

    let left = find(&marker).await;
    println!(
        "{} at the end: {} rclones left",
        if left.is_empty() { "ok   " } else { "WRONG" },
        left.len()
    );
    report.is_ok &= left.is_empty();
    let _ = std::fs::remove_dir_all(folder);
    report.is_ok
}

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        [rclone] => {
            println!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
            let is_ok = run_test(rclone).await;
            println!(
                "{}",
                if is_ok {
                    "THE DESIGN WORKS HERE"
                } else {
                    "THE DESIGN DOESN'T WORK HERE"
                }
            );
            if is_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        [rclone, folder, marker, protection] => {
            run_app(
                rclone.clone(),
                folder.clone(),
                marker.clone(),
                protection == "protected",
            )
            .await;
            ExitCode::SUCCESS
        }
        _ => panic!("give the path of rclone"),
    }
}
