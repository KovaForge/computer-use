//! The live suite's harness (#36): a REAL Claude Code drives the real shim,
//! daemon and screens on a real Linux machine, with nothing of the user's
//! but Claude Code's own login.
//!
//! Each scenario gets a [`Live`]: a throwaway dir under /tmp with the
//! daemon's runtime, state, config and data dirs, a private D-Bus session
//! bus (its own `dbus-daemon`, a config with an explicit `<listen>` and no
//! service dirs) with a fake notification service on it, a tiny web server
//! on loopback, and the live-view tests' fake desktop (`view_support`: a
//! host compositor in the test and a fake Hyprland) for the views to open
//! on. Every program is started with a cleared environment, so nothing
//! reaches the user's desktop, Hyprland, session bus, notification service,
//! runtime dir or hypr-computer state. Claude Code runs with the user's
//! `HOME` (for its login), `--strict-mcp-config` and only this daemon's shim,
//! `--setting-sources project` in an empty dir (none of the user's hooks or
//! settings), and `--no-session-persistence`.
//!
//! The scenarios are `#[ignore]`d, so `cargo test --workspace` only builds
//! them; they run with `--ignored` and `HC_LIVE=1`, which `tests/live/run.sh`
//! sets. They cost money: each Claude Code run is a few cents (haiku).
//!
//! Environment:
//! - `HC_LIVE=1`: required; without it a scenario fails at once, saying so.
//! - `HC_LIVE_BIN`: the dir with the binaries under test (`run.sh` builds a
//!   release build and sets it). Without it they are built here, `--release`.
//! - `HC_LIVE_CLAUDE`: the `claude` program (default: `claude` on PATH).
//! - `HC_LIVE_MODEL`: the model (default `haiku`).
//! - `HC_LIVE_CLAUDE_SECS`: how long one Claude Code run may take (default 240).

// Each scenario uses a different subset of these helpers.
#![allow(dead_code, unused_imports)]

#[path = "../spec29/bus.rs"]
pub mod bus;
pub mod claude;
#[path = "../spec29/notifications.rs"]
pub mod notifications;
pub mod web;

use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::support::app::Log;
use crate::support::{self, Daemon, Ran};
use crate::view_support::Desktop;

pub use bus::Bus;
pub use claude::{Call, Claude, Transcript};
pub use notifications::{Mode, Notifications, Notify};
pub use web::Web;

/// The agent's screen, as its tools describe it.
pub const WIDTH: i64 = 1280;
pub const HEIGHT: i64 = 800;

/// Fails the scenario unless the suite was asked for: it runs a real Claude
/// Code, which costs money, so `--include-ignored` alone doesn't start it.
pub fn require_live() {
    if std::env::var_os("HC_LIVE").as_deref() != Some(OsStr::new("1")) {
        panic!(
            "this is a live scenario: it drives a real Claude Code (and costs money). \
             Run the suite with tests/live/run.sh, or set HC_LIVE=1 and pass --ignored."
        );
    }
}

/// A binary under test: from `$HC_LIVE_BIN`, or else a release build made
/// here once per run.
pub fn bin(name: &str) -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        if let Some(dir) = std::env::var_os("HC_LIVE_BIN") {
            return PathBuf::from(dir);
        }
        let target = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let status = Command::new(env!("CARGO"))
            .args(["build", "--quiet", "--release", "--workspace", "--bins"])
            .arg("--manifest-path")
            .arg(workspace.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .status()
            .unwrap();
        assert!(status.success(), "building the binaries under test failed");
        target.join("release")
    });
    let path = dir.join(name);
    assert!(
        path.is_file(),
        "there is no {} (HC_LIVE_BIN must hold the daemon, shim, screen, hypr-computer \
         and hc-test-app)",
        path.display()
    );
    path
}

/// Waits up to `timeout` for `cond`.
pub fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// A token no other run has, for sentinels and cookies.
pub fn token(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{prefix}{}x{nanos:08x}", std::process::id())
}

/// One scenario's world. Fields drop in order: the daemon first, the
/// desktop last.
pub struct Live {
    pub daemon: Daemon,
    pub notifications: Notifications,
    bus: Bus,
    pub web: Web,
    pub desk: Desktop,
}

impl Live {
    /// A world with a daemon on the fake desktop, the private bus and its
    /// notification service, and the web server.
    pub fn start() -> Live {
        Self::start_with(|_| {})
    }

    /// As [`Live::start`], after `before` has set things up (a config file,
    /// say) in the dir the world lives in, before the daemon starts.
    pub fn start_with(before: impl FnOnce(&Path)) -> Live {
        require_live();
        let desk = Desktop::new();
        let root = desk.env.path("");
        for dir in ["state", "config", "data", "cwd"] {
            let p = root.join(dir);
            fs::create_dir(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let bus = Bus::start(&root.join("bus"));
        let notifications = Notifications::start(&bus.address, Mode::Up);
        let web = Web::start();
        before(&root);
        let cmd = user_command(&desk, &bus, &bin("hypr-computer-daemon"));
        let daemon = Daemon::spawn(&desk.env, cmd, "daemon.log");
        let live = Live {
            daemon,
            notifications,
            bus,
            web,
            desk,
        };
        live.assert_isolated(live.daemon_pid());
        live
    }

    /// The world's dir: everything of this scenario is under it.
    pub fn root(&self) -> PathBuf {
        self.desk.env.path("")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.desk.env.runtime_dir()
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root().join("state")
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root().join("config")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root().join("data")
    }

    /// The dir Claude Code runs in: empty, so it has no project settings.
    pub fn cwd(&self) -> PathBuf {
        self.root().join("cwd")
    }

    /// The daemon's action logs.
    pub fn log_dir(&self) -> PathBuf {
        self.state_dir().join("hypr-computer").join("log")
    }

    pub fn bus_address(&self) -> &str {
        &self.bus.address
    }

    fn daemon_pid(&self) -> u32 {
        // The daemon is the one process started with this world's state dir
        // and the daemon's binary.
        let exe = bin("hypr-computer-daemon");
        let pids = processes_mentioning(&self.root());
        pids.into_iter()
            .find(|pid| fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|e| e == exe))
            .unwrap_or_else(|| panic!("can't find the daemon's process"))
    }

    /// Fails unless process `pid` has only this world's desktop, bus and
    /// dirs: never the user's.
    pub fn assert_isolated(&self, pid: u32) {
        let environ = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let vars: Vec<(String, String)> = environ
            .split(|b| *b == 0)
            .filter_map(|kv| {
                let kv = String::from_utf8_lossy(kv);
                kv.split_once('=')
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
            })
            .collect();
        let get = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let root = self.root().display().to_string();
        let under_root = |k: &str| get(k).is_some_and(|v| v.contains(&root));
        for k in [
            "XDG_RUNTIME_DIR",
            "XDG_STATE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "HOME",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            assert!(
                under_root(k),
                "process {pid} has {k}={:?}, not one of this scenario's own",
                get(k)
            );
        }
        for k in ["WAYLAND_DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE"] {
            let real = std::env::var(k).ok().filter(|v| !v.is_empty());
            if real.is_some() {
                assert_ne!(
                    get(k),
                    real,
                    "process {pid} has the user's own {k}: it could reach their desktop"
                );
            }
        }
    }

    /// Runs `hypr-computer <args>` as the user does, in this world.
    pub fn hypr_computer(&self, args: &[&str]) -> Ran {
        let mut child = user_command(&self.desk, &self.bus, &bin("hypr-computer"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let status = support::wait_exit(&mut child, Duration::from_secs(40));
        let Some(status) = status else {
            let _ = child.kill();
            let _ = child.wait();
            panic!("`hypr-computer {}` didn't finish in 40 s", args.join(" "));
        };
        let (mut stdout, mut stderr) = (String::new(), String::new());
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        Ran {
            success: status.success(),
            stdout,
            stderr,
        }
    }

    /// Runs `hypr-computer <args>` and fails unless it succeeds; its output.
    pub fn user_runs(&self, args: &[&str]) -> String {
        let ran = self.hypr_computer(args);
        assert!(
            ran.success,
            "`hypr-computer {}` failed:\n{}{}",
            args.join(" "),
            ran.stdout,
            ran.stderr
        );
        ran.stdout
    }

    /// Starts a real Claude Code on `prompt`, with this daemon's shim as its
    /// only MCP server.
    pub fn claude(&self, prompt: &str) -> Claude {
        Claude::start(self, prompt)
    }

    /// Runs a real Claude Code on `prompt` to the end.
    pub fn run_claude(&self, prompt: &str) -> Transcript {
        self.claude(prompt).finish()
    }

    /// A log file for an `hc-test-app` of this world.
    pub fn app_log(&self) -> Log {
        Log::new(&self.desk.env)
    }

    /// Every record of the action log, oldest file first.
    pub fn action_log(&self) -> Vec<Value> {
        let mut files: Vec<PathBuf> = fs::read_dir(self.log_dir())
            .map(|d| d.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        files.retain(|f| f.extension().is_some_and(|x| x == "jsonl"));
        files.sort();
        files
            .iter()
            .flat_map(|f| {
                fs::read_to_string(f)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect::<Vec<Value>>()
            })
            .collect()
    }

    /// Everything that might explain a failure.
    pub fn report(&self) -> String {
        format!(
            "daemon log:\n{}\n{}",
            self.daemon.log(),
            self.desk.hypr.report()
        )
    }

    /// Ends the scenario: stops the daemon as the session's end does
    /// (SIGTERM), takes the world down, and fails if any process started
    /// for it is still running.
    pub fn end(self) {
        let root = self.root();
        let Live {
            mut daemon,
            notifications,
            bus,
            web,
            desk,
        } = self;
        daemon.terminate();
        drop(daemon);
        drop(notifications);
        drop(bus);
        drop(web);
        // The desktop goes last: its tempdir is the root.
        let left = |root: &Path| processes_mentioning(root);
        let ok = wait_until(Duration::from_secs(10), || left(&root).is_empty());
        let described: Vec<String> = left(&root).iter().map(|p| describe(*p)).collect();
        drop(desk);
        assert!(
            ok,
            "processes of this scenario were left running after its daemon stopped: {described:?}"
        );
    }
}

/// A command as run in the user's session of `desk`: its fake desktop, the
/// private bus, and this world's own dirs, and nothing else.
fn user_command(desk: &Desktop, bus: &Bus, program: &Path) -> Command {
    let root = desk.env.path("");
    let mut cmd = desk.command(program);
    cmd.env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
        .env("LANG", "C.UTF-8");
    cmd
}

/// The processes (of this user: others' can't be read) whose command line
/// or environment names `path`, this test's own process left out.
pub fn processes_mentioning(path: &Path) -> Vec<u32> {
    let needle = path.display().to_string();
    let needle = needle.trim_end_matches('/').as_bytes().to_vec();
    let me = std::process::id();
    let mut found = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else {
        return found;
    };
    for entry in dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me || !running(pid) {
            continue;
        }
        let mentions = ["cmdline", "environ"].iter().any(|f| {
            fs::read(format!("/proc/{pid}/{f}"))
                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_slice()))
        });
        if mentions {
            found.push(pid);
        }
    }
    found
}

/// Whether `pid` is a live process (not a zombie).
pub fn running(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rfind(')')
            .and_then(|i| stat[i + 1..].split_whitespace().next())
            .is_some_and(|state| state != "Z" && state != "X"),
        Err(_) => false,
    }
}

/// `pid` and its command line, for a failure message.
pub fn describe(pid: u32) -> String {
    let cmdline = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
    format!("{pid}: {}", cmdline.trim())
}

/// The events of an `hc-test-app` log, waiting until `cond` holds of them.
pub fn wait_for_events(
    log: &Log,
    timeout: Duration,
    cond: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    let mut events = Vec::new();
    wait_until(timeout, || {
        events = log.events();
        cond(&events)
    });
    events
}
