//! #168: nothing an agent ran outlives its session, windowless programs
//! included (#24, #25). A program the agent's screen started that never opens
//! a window, one that detaches into a session of its own as a daemon does,
//! one whose `launch_app` is still waiting for its window, and a browser that
//! never opens a window or answers, are all gone soon after the session ends,
//! however it ends: the daemon is sent SIGTERM, the agent disconnects, or the
//! agent is killed.
//!
//! "Soon" is the bound the earlier tests set: a second ([`CLEANUP_BOUND`]:
//! #24 for a killed agent's screen, #72 for the whole daemon on SIGTERM, a
//! stuck session included), and for the agent's browser once its agent has
//! gone, the five seconds `browser_lockdown_spec` gives a real one
//! ([`BROWSER_BOUND`]). Each is counted from the moment the session's end is
//! set off: SIGTERM sent, the agent's stdin closed, or the agent killed.
//!
//! The programs are found by a marker the test controls, never by a pid they
//! report (an app may see itself under another pid, see #167): each script
//! exports `HC168_MARK=<unique>` before starting anything, so every process
//! it starts carries it in its environment, and the script itself names it on
//! its command line. Whatever a test leaves running is ended by that marker
//! when the test ends, pass or fail.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use support::{Daemon, Env, TIMEOUT};

/// How soon after the session's end is set off every process it started must
/// be gone: #24's bound for a killed agent's screen, and #72's for SIGTERM.
const CLEANUP_BOUND: Duration = Duration::from_secs(1);

/// The same for the agent's browser once its agent has disconnected or been
/// killed: `browser_lockdown_spec`'s bound for a real browser.
const BROWSER_BOUND: Duration = Duration::from_secs(5);

/// How long `launch_app` may take to answer: a program that opens no window
/// is waited for (about ten seconds) before the agent is told.
const LAUNCH_ANSWER: Duration = Duration::from_secs(30);

/// How the session ends.
#[derive(Clone, Copy, Debug)]
enum End {
    /// The daemon is sent SIGTERM.
    DaemonSigterm,
    /// The agent disconnects: it closes the shim's stdin, and the shim exits.
    AgentDisconnects,
    /// The agent's shim is killed with SIGKILL.
    AgentKilled,
}

/// What the agent starts. Every script exports the marker first.
#[derive(Clone, Copy, Debug)]
enum Program {
    /// A program that runs on and never opens a window: `launch_app` has
    /// answered that no window opened, and the program is still running.
    Sleeper,
    /// A launcher that leaves a windowless helper in the background and a
    /// fully detached daemon (double fork, `setsid`, stdio closed, `cd /`),
    /// and exits at once; `launch_app` has answered.
    Daemonizer,
    /// The sleeper, with the session ending while `launch_app` is still
    /// waiting for its window.
    StillLaunching,
    /// The agent's browser (`$HYPR_COMPUTER_BROWSER`), started by
    /// `open_url`, which never opens a window or answers on its DevTools
    /// pipe; the session ends while `open_url` waits for it.
    Browser,
}

impl Program {
    fn script(self, mark: &str) -> String {
        let export = format!("export HC168_MARK='{mark}'");
        match self {
            Program::Sleeper | Program::StillLaunching | Program::Browser => {
                format!("{export}; exec sleep 600")
            }
            Program::Daemonizer => format!(
                "{export}; sleep 601 & \
                 (cd / && setsid sleep 602 </dev/null >/dev/null 2>&1 &); exit 0"
            ),
        }
    }

    /// The programs that must be running before the session ends, as the
    /// first words of their command lines.
    fn running(self) -> &'static [&'static str] {
        match self {
            Program::Daemonizer => &["sleep 601", "sleep 602"],
            _ => &["sleep 600"],
        }
    }

    /// How soon after the session's end is set off it must all be gone.
    fn bound(self, end: End) -> Duration {
        match (self, end) {
            (Program::Browser, End::AgentDisconnects | End::AgentKilled) => BROWSER_BOUND,
            _ => CLEANUP_BOUND,
        }
    }
}

/// A process found by the marker.
#[derive(Debug)]
struct Found {
    pid: u32,
    ppid: String,
    session: String,
    cmdline: String,
}

/// Every live process carrying `mark`: in its environment (exactly
/// `HC168_MARK=<mark>`), or on its command line. Zombies, which hold
/// nothing, read as neither.
fn marked(mark: &str) -> Vec<Found> {
    let entry = format!("HC168_MARK={mark}");
    let Ok(procs) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for proc in procs.filter_map(Result::ok) {
        let Some(pid) = proc
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let environ = fs::read(proc.path().join("environ")).unwrap_or_default();
        let in_env = environ.split(|b| *b == 0).any(|v| v == entry.as_bytes());
        let cmdline = fs::read(proc.path().join("cmdline")).unwrap_or_default();
        let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if !in_env && !cmdline.contains(mark) {
            continue;
        }
        // stat: "pid (comm) state ppid pgrp session ..."
        let stat = fs::read_to_string(proc.path().join("stat")).unwrap_or_default();
        let after = stat.rsplit_once(')').map(|(_, rest)| rest).unwrap_or("");
        let fields: Vec<&str> = after.split_whitespace().collect();
        if fields.first() == Some(&"Z") {
            continue;
        }
        found.push(Found {
            pid,
            ppid: fields.get(1).unwrap_or(&"?").to_string(),
            session: fields.get(3).unwrap_or(&"?").to_string(),
            cmdline: cmdline.trim().to_owned(),
        });
    }
    found
}

/// A marker unique to this test run, and the guard that ends whatever still
/// carries it when the test ends.
struct Mark(String);

impl Mark {
    fn new(program: Program, end: End) -> Mark {
        static N: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Mark(format!(
            "hc168-{}-{}-{nanos}-{program:?}-{end:?}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ))
    }
}

impl Drop for Mark {
    /// Ends every process that still carries the marker, by pid, so nothing
    /// the test started is left on the machine.
    fn drop(&mut self) {
        for _ in 0..3 {
            let left = marked(&self.0);
            if left.is_empty() {
                return;
            }
            for p in left {
                let _ = Command::new("kill")
                    .args(["-KILL", &p.pid.to_string()])
                    .stderr(Stdio::null())
                    .status();
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// An agent on the real shim, as `support::Shim`, but patient enough to wait
/// out `launch_app` of a program that opens no window.
struct Agent {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Agent {
    /// An agent whose screen is ready.
    fn ready(env: &Env) -> Agent {
        let mut child = env
            .command(&support::shim_bin())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut agent = Agent {
            stdin: child.stdin.take(),
            child,
            lines,
            next_id: 0,
        };
        let hello = agent.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "workspace-tests", "version": "0"}
            }),
            TIMEOUT,
        );
        assert!(hello.get("error").is_none(), "initialize failed: {hello}");
        agent.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        let end = Instant::now() + TIMEOUT;
        loop {
            let shot = agent.call("screenshot", json!({}), TIMEOUT);
            if shot["isError"] != json!(true) {
                return agent;
            }
            assert!(
                shot.to_string().contains("still starting") && Instant::now() < end,
                "screenshot failed: {shot}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("the agent disconnected");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("no answer to {method} within {timeout:?}: {e}"));
            let msg: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("not JSON from the shim ({e}): {line}"));
            if msg["id"] == json!(id) {
                return msg;
            }
        }
    }

    fn call(&mut self, name: &str, arguments: Value, timeout: Duration) -> Value {
        let resp = self.request(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            timeout,
        );
        assert!(resp.get("error").is_none(), "{name} failed: {resp}");
        resp["result"].clone()
    }

    /// Sends a tool call and doesn't wait for its answer.
    fn call_without_waiting(&mut self, name: &str, arguments: Value) {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}}));
    }

    /// Closes the shim's stdin, as an agent that quits does, and waits for
    /// the shim to exit.
    fn disconnect(&mut self) {
        self.stdin = None;
        support::wait_exit(&mut self.child, TIMEOUT)
            .expect("the shim didn't exit once its agent disconnected");
    }

    fn kill_9(&mut self) {
        support::kill_9(self.child.id());
        support::wait_exit(&mut self.child, TIMEOUT).expect("the shim survived SIGKILL");
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn describe(found: &[Found]) -> String {
    found
        .iter()
        .map(|p| {
            format!(
                "  pid {} (ppid {}, session {}): {}",
                p.pid, p.ppid, p.session, p.cmdline
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Launches `program` on the agent's screen, checks it is running (and has
/// opened no window), ends the session as `end` says, and asserts that no
/// process carrying the marker is left within its bound ([`Program::bound`]).
fn nothing_outlives_the_session(program: Program, end: End) {
    let mark = Mark::new(program, end);
    let env = Env::new();
    let mut cmd = env.command(&support::daemon_bin());
    if let Program::Browser = program {
        let browser = env.path("browser.sh");
        fs::write(
            &browser,
            format!("#!/bin/sh\n{}\n", program.script(&mark.0)),
        )
        .unwrap();
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).unwrap();
        cmd.env("HYPR_COMPUTER_BROWSER", &browser);
    }
    let mut daemon = Daemon::spawn(&env, cmd, "daemon.log");
    let mut agent = Agent::ready(&env);

    let launch = json!({"app": "sh", "args": ["-c", program.script(&mark.0)]});
    match program {
        Program::Sleeper | Program::Daemonizer => {
            let result = agent.call("launch_app", launch, LAUNCH_ANSWER);
            assert_ne!(
                result["isError"],
                json!(true),
                "launch_app of a windowless {program:?} failed: {result}"
            );
            assert!(
                !result.to_string().contains("window is on your screen"),
                "{program:?} opens no window, but launch_app says it did: {result}"
            );
        }
        // Not answered before the session ends: the call is still waiting
        // for a window (or a browser) that never comes.
        Program::StillLaunching => agent.call_without_waiting("launch_app", launch),
        Program::Browser => {
            agent.call_without_waiting("open_url", json!({"url": "http://127.0.0.1:9/"}));
        }
    }

    // Everything it starts is running before the session ends.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let found = marked(&mark.0);
        let missing: Vec<&str> = program
            .running()
            .iter()
            .copied()
            .filter(|want| !found.iter().any(|p| p.cmdline.starts_with(want)))
            .collect();
        if missing.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{program:?}: {missing:?} never ran on the agent's screen; marked processes:\n{}\n\
             daemon log:\n{}",
            describe(&found),
            daemon.log()
        );
        thread::sleep(Duration::from_millis(20));
    }

    let ended = Instant::now();
    match end {
        // Not waited for here: the daemon must be gone within the bound
        // too, which is checked once the processes have been.
        End::DaemonSigterm => {
            let ok = Command::new("kill")
                .args(["-TERM", &daemon.pid().to_string()])
                .status()
                .unwrap()
                .success();
            assert!(ok, "kill -TERM of the daemon failed");
        }
        End::AgentDisconnects => agent.disconnect(),
        End::AgentKilled => agent.kill_9(),
    }

    // Gone by `ended + bound`: the look that finds nothing must have started
    // within the bound, so a call above that blocked past it fails too.
    let bound = program.bound(end);
    let (mut after, mut left) = (ended.elapsed(), marked(&mark.0));
    while !left.is_empty() && ended.elapsed() < bound {
        thread::sleep(Duration::from_millis(10));
        (after, left) = (ended.elapsed(), marked(&mark.0));
    }
    assert!(
        left.is_empty(),
        "{after:?} after the session's end was set off ({end:?}; the bound is {bound:?}), \
         {program:?} left these running, which the agent started on its screen:\n{}\n\
         daemon log:\n{}",
        describe(&left),
        daemon.log()
    );
    assert!(
        after <= bound,
        "what {program:?} started was gone only {after:?} after the session's end was set off \
         ({end:?}); the bound is {bound:?}:\ndaemon log:\n{}",
        daemon.log()
    );

    if let End::DaemonSigterm = end {
        let status = daemon.wait_exit(TIMEOUT);
        let took = ended.elapsed();
        let log = daemon.log();
        let status = status.unwrap_or_else(|| panic!("the daemon ignored SIGTERM:\n{log}"));
        assert!(
            status.success() && took <= CLEANUP_BOUND,
            "the daemon exited with {status}, {took:?} after SIGTERM; it must exit 0 within \
             {CLEANUP_BOUND:?}:\n{log}"
        );
    }
}

#[test]
fn a_windowless_program_ends_when_the_daemon_is_sent_sigterm() {
    nothing_outlives_the_session(Program::Sleeper, End::DaemonSigterm);
}

#[test]
fn a_windowless_program_ends_when_the_agent_disconnects() {
    nothing_outlives_the_session(Program::Sleeper, End::AgentDisconnects);
}

#[test]
fn a_windowless_program_ends_when_the_agent_is_killed() {
    nothing_outlives_the_session(Program::Sleeper, End::AgentKilled);
}

#[test]
fn a_program_that_daemonizes_ends_when_the_daemon_is_sent_sigterm() {
    nothing_outlives_the_session(Program::Daemonizer, End::DaemonSigterm);
}

#[test]
fn a_program_that_daemonizes_ends_when_the_agent_disconnects() {
    nothing_outlives_the_session(Program::Daemonizer, End::AgentDisconnects);
}

#[test]
fn a_program_that_daemonizes_ends_when_the_agent_is_killed() {
    nothing_outlives_the_session(Program::Daemonizer, End::AgentKilled);
}

#[test]
fn a_program_still_launching_ends_when_the_daemon_is_sent_sigterm() {
    nothing_outlives_the_session(Program::StillLaunching, End::DaemonSigterm);
}

#[test]
fn a_program_still_launching_ends_when_the_agent_disconnects() {
    nothing_outlives_the_session(Program::StillLaunching, End::AgentDisconnects);
}

#[test]
fn a_program_still_launching_ends_when_the_agent_is_killed() {
    nothing_outlives_the_session(Program::StillLaunching, End::AgentKilled);
}

#[test]
fn a_windowless_browser_ends_when_the_daemon_is_sent_sigterm() {
    nothing_outlives_the_session(Program::Browser, End::DaemonSigterm);
}

#[test]
fn a_windowless_browser_ends_when_the_agent_disconnects() {
    nothing_outlives_the_session(Program::Browser, End::AgentDisconnects);
}

#[test]
fn a_windowless_browser_ends_when_the_agent_is_killed() {
    nothing_outlives_the_session(Program::Browser, End::AgentKilled);
}
