//! `hypr-computer check`: the self-check of the install this CLI belongs to,
//! the binaries next to it, which the installer runs before it registers any
//! client and before an update replaces what works.
//!
//! It runs those binaries as an agent would, on a daemon of their own in a
//! private runtime dir: after an update the user's daemon may still run the
//! old binaries, and the check must never touch the user's desktop or open a
//! session on the daemon serving their agents. The private daemon gets no
//! desktop and no session bus, so it shows no live view and no notice.

use std::fs::{self, DirBuilder, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use domain::limits::CHROMIUM_PROGRAMS;
use domain::paths;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};

const DAEMON: &str = "hypr-computer-daemon";
const SHIM: &str = "hypr-computer-shim";
const SCREEN: &str = "hypr-computer-screen";
const REINSTALL: &str =
    "re-run the install command: curl -fsSL malik-na.github.io/hypr-computer | bash";
/// How long the daemon may take to listen, and to answer the handshake.
const START_TIME: Duration = Duration::from_secs(15);
/// How long the screen may take to give its first screenshot.
const SCREEN_TIME: Duration = Duration::from_secs(25);
/// How long the daemon may take to end its sessions once told to stop.
const STOP_TIME: Duration = Duration::from_secs(5);

/// The checks' results, printed as they come.
#[derive(Default)]
struct Report {
    failed: bool,
}

impl Report {
    fn pass(&mut self, line: &str) {
        println!("PASS {line}");
    }
    fn warn(&mut self, line: &str) {
        println!("WARN {line}");
    }
    fn fail(&mut self, line: &str) {
        println!("FAIL {line}");
        self.failed = true;
    }
}

pub fn run() -> ExitCode {
    let mut report = Report::default();
    match std::env::current_exe() {
        Ok(cli) => binaries(&mut report, cli.parent().unwrap_or(Path::new("/"))),
        Err(e) => report.fail(&format!("can't find the hypr-computer program itself: {e}")),
    }
    socket(&mut report);
    browser(&mut report);
    if report.failed {
        return ExitCode::FAILURE;
    }
    println!("hypr-computer is ready.");
    ExitCode::SUCCESS
}

/// The binaries in `dir`, then a session on a daemon of their own.
fn binaries(report: &mut Report, dir: &Path) {
    let mut whole = true;
    for name in [DAEMON, SHIM, SCREEN] {
        let path = dir.join(name);
        match path.metadata() {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            Ok(_) => {
                report.fail(&format!(
                    "{} isn't an executable program: {REINSTALL}",
                    path.display()
                ));
                whole = false;
            }
            Err(_) => {
                report.fail(&format!(
                    "{name} is missing from {}: {REINSTALL}",
                    dir.display()
                ));
                whole = false;
            }
        }
    }
    if !whole {
        return;
    }
    report.pass(&format!(
        "{DAEMON}, {SHIM} and {SCREEN} are in {}",
        dir.display()
    ));
    match Private::start(dir) {
        Ok(mut private) => {
            private.session(report, dir);
            private.stop();
        }
        Err(why) => report.fail(&why),
    }
}

/// A daemon of the install's own, in a private runtime dir it is removed with.
struct Private {
    root: PathBuf,
    daemon: Option<Child>,
}

impl Private {
    fn start(dir: &Path) -> Result<Self, String> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute() && d.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("hypr-computer-check.{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        DirBuilder::new().mode(0o700).create(&root).map_err(|e| {
            format!(
                "can't make a private dir for the check, {}: {e}",
                root.display()
            )
        })?;
        let mut private = Private { root, daemon: None };
        let log = File::create(private.root.join("daemon.log"))
            .map_err(|e| format!("can't make the check's daemon log: {e}"))?;
        let daemon = private
            .command(&dir.join(DAEMON))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .map_err(|e| {
                format!(
                    "the {DAEMON} in {} can't start: {e}. {REINSTALL}",
                    dir.display()
                )
            })?;
        private.daemon = Some(daemon);
        Ok(private)
    }

    /// `program` with only the environment the check's own daemon needs:
    /// the private runtime and state dirs, and no desktop or session bus.
    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear();
        for keep in [
            "PATH",
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "HYPR_COMPUTER_BROWSER",
            "LANG",
        ] {
            if let Some(value) = std::env::var_os(keep) {
                cmd.env(keep, value);
            }
        }
        cmd.env("XDG_RUNTIME_DIR", &self.root)
            .env("XDG_STATE_HOME", self.root.join("state"));
        cmd
    }

    /// Whether the daemon still runs.
    fn daemon_runs(&mut self) -> bool {
        self.daemon
            .as_mut()
            .is_some_and(|d| matches!(d.try_wait(), Ok(None)))
    }

    /// Why the daemon can't serve, with the last thing it said.
    fn daemon_failed(&mut self, dir: &Path, what: &str) -> String {
        let said = fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default();
        let last = said
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        let said = if last.is_empty() {
            String::new()
        } else {
            format!(" ({})", last.trim())
        };
        format!(
            "the {DAEMON} in {} can't serve an agent: {what}{said}. {REINSTALL}",
            dir.display()
        )
    }

    /// An agent's session through the shim: the handshake, then a screenshot.
    fn session(&mut self, report: &mut Report, dir: &Path) {
        let socket = match paths::daemon_socket(Some(self.root.as_os_str())) {
            Ok(socket) => socket,
            Err(e) => return report.fail(&e.to_string()),
        };
        let end = Instant::now() + START_TIME;
        while !socket.exists() {
            if !self.daemon_runs() {
                let why = self.daemon_failed(dir, "it exited as it started");
                return report.fail(&why);
            }
            if Instant::now() > end {
                let why = self.daemon_failed(dir, "it didn't listen on its socket");
                return report.fail(&why);
            }
            thread::sleep(Duration::from_millis(20));
        }
        let mut agent = match Agent::start(self.command(&dir.join(SHIM))) {
            Ok(agent) => agent,
            Err(e) => {
                return report.fail(&format!(
                    "the {SHIM} in {} can't start: {e}. {REINSTALL}",
                    dir.display()
                ));
            }
        };
        let handshake = agent.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hypr-computer check", "version": env!("CARGO_PKG_VERSION")}
            }),
            START_TIME,
        );
        if let Err(why) = handshake.and_then(|r| answer(&r).map(drop)) {
            let why = if self.daemon_runs() {
                format!(
                    "the {SHIM} in {} can't reach its daemon: {why}. {REINSTALL}",
                    dir.display()
                )
            } else {
                self.daemon_failed(dir, &format!("it stopped ({why})"))
            };
            return report.fail(&why);
        }
        agent.notify("notifications/initialized");
        report.pass("the daemon serves an agent");

        let end = Instant::now() + SCREEN_TIME;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let result = agent
                .request(
                    "tools/call",
                    json!({"name": "screenshot", "arguments": {}}),
                    left,
                )
                .and_then(|r| answer(&r));
            match result {
                Ok(result) if result["isError"] != json!(true) => {
                    report.pass("an agent's screen starts and takes a screenshot");
                    break;
                }
                Ok(result) if text(&result).contains("still starting") && Instant::now() < end => {
                    thread::sleep(Duration::from_millis(50));
                }
                Ok(result) => {
                    report.fail(&format!(
                        "the agent's screen, {} in {}, can't start: {}. {REINSTALL}",
                        SCREEN,
                        dir.display(),
                        text(&result)
                    ));
                    break;
                }
                Err(why) if self.daemon_runs() => {
                    report.fail(&format!(
                        "the agent's screen, {} in {}, can't start: {why}. {REINSTALL}",
                        SCREEN,
                        dir.display()
                    ));
                    break;
                }
                Err(why) => {
                    let why = self.daemon_failed(dir, &format!("it stopped ({why})"));
                    report.fail(&why);
                    break;
                }
            }
        }
        agent.close();
    }

    /// Stops the daemon, which ends its sessions and their screens, then
    /// removes the private dir.
    fn stop(mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            let pid = i32::try_from(daemon.id()).ok().and_then(Pid::from_raw);
            if let Some(pid) = pid {
                let _ = kill_process(pid, Signal::TERM);
            }
            let end = Instant::now() + STOP_TIME;
            while matches!(daemon.try_wait(), Ok(None)) && Instant::now() < end {
                thread::sleep(Duration::from_millis(20));
            }
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        if let Some(daemon) = self.daemon.as_mut() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The check, as an agent: the shim, and the lines it prints.
struct Agent {
    shim: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Agent {
    fn start(mut cmd: Command) -> std::io::Result<Self> {
        let mut shim = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = shim.stdin.take();
        let (tx, lines) = mpsc::channel();
        if let Some(stdout) = shim.stdout.take() {
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        Ok(Agent {
            shim,
            stdin,
            lines,
            next_id: 0,
        })
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or("the shim's input is closed")?;
        writeln!(stdin, "{message}")
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("the shim stopped reading: {e}"))
    }

    fn notify(&mut self, method: &str) {
        let _ = self.send(&json!({"jsonrpc": "2.0", "method": method}));
    }

    /// Sends a request and waits up to `wait` for its answer.
    fn request(&mut self, method: &str, params: Value, wait: Duration) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let end = Instant::now() + wait;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => {
                    format!("no answer to {method} in {}s", wait.as_secs())
                }
                mpsc::RecvTimeoutError::Disconnected => "the connection closed".to_owned(),
            })?;
            let message: Value = serde_json::from_str(&line)
                .map_err(|e| format!("it answered something that isn't JSON ({e})"))?;
            if message["id"] == json!(id) {
                return Ok(message);
            }
        }
    }

    /// Closes the shim's input, which ends the session, and waits for it.
    fn close(mut self) {
        drop(self.stdin.take());
        let end = Instant::now() + STOP_TIME;
        while matches!(self.shim.try_wait(), Ok(None)) && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.shim.kill();
        let _ = self.shim.wait();
    }
}

/// The result of a JSON-RPC answer, or its error.
fn answer(message: &Value) -> Result<Value, String> {
    match message.get("error") {
        Some(error) => Err(format!("it answered with an error: {error}")),
        None => Ok(message["result"].clone()),
    }
}

/// The text of a tool's result.
fn text(result: &Value) -> String {
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the user's systemd socket is active, which starts their daemon on
/// an agent's first connection.
fn socket(report: &mut Report) {
    let active = Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", "hypr-computer.socket"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if active {
        report.pass("hypr-computer.socket is active: the daemon starts when an agent connects");
    } else {
        report.fail(
            "hypr-computer.socket isn't active, so no agent can reach the daemon: \
             systemctl --user enable --now hypr-computer.socket",
        );
    }
}

/// A Chromium-family browser for open_url.
fn browser(report: &mut Report) {
    let is_exec = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let find_on_path = |name: &Path| {
        std::env::split_paths(&path_env)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(name))
            .find(|p| is_exec(p))
    };
    if let Some(given) = std::env::var_os("HYPR_COMPUTER_BROWSER").filter(|b| !b.is_empty()) {
        let path = Path::new(&given);
        let resolved = if path.components().count() == 1 {
            find_on_path(path)
        } else {
            is_exec(path).then(|| path.to_path_buf())
        };
        if let Some(found) = resolved {
            return report.pass(&format!(
                "browser: {} (HYPR_COMPUTER_BROWSER)",
                found.display()
            ));
        }
        return report.warn(&format!(
            "HYPR_COMPUTER_BROWSER ({}) is missing or not executable: open_url won't work",
            path.display()
        ));
    }
    let found = CHROMIUM_PROGRAMS
        .iter()
        .find_map(|name| find_on_path(Path::new(name)));
    match found {
        Some(program) => report.pass(&format!("browser: {}", program.display())),
        None => report.warn(&format!(
            "no Chromium-family browser on PATH (looked for {}): open_url won't work until you install Chromium",
            CHROMIUM_PROGRAMS.join(", ")
        )),
    }
}
