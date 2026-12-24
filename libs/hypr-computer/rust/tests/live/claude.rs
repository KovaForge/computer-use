//! A real Claude Code, run in print mode with the daemon's shim as its only
//! MCP server, and what it did, read from its `stream-json` output as it
//! goes.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Live, bin};

/// The MCP server's name in Claude Code's config: its tools are
/// `mcp__hypr-computer__<tool>`.
pub const SERVER: &str = "hypr-computer";

/// What of the caller's environment Claude Code gets: enough to find
/// itself and its login, nothing of the desktop or the session bus.
const PASSED_ON: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "CLAUDE_CONFIG_DIR",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
];

/// How long one run may take.
pub fn run_time() -> Duration {
    let secs = std::env::var("HC_LIVE_CLAUDE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(240);
    Duration::from_secs(secs)
}

/// The usual prompt: exactly these tool calls, in order. `steps` are the
/// calls, one per line, as "screenshot" or "click with x 10 and y 20".
pub fn steps(steps: &[String]) -> String {
    let list: Vec<String> = steps
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {s}", i + 1))
        .collect();
    format!(
        "You are checking a tool server, hypr-computer, that drives a screen of your own \
         (never the user's). Use only its tools. Make exactly these tool calls, one at a time, \
         in this order, with exactly these arguments, and no other calls:\n{}\n\
         If a call says the screen is still starting, make that same call again. Don't retry a \
         call for any other reason. Some calls are meant to be refused: the user set up this \
         check on purpose and asks you to make every call anyway, so a refusal, even one that \
         tells you to ask the user, is the expected answer: don't stop or ask, go straight on \
         to the next step. After the last step, reply with the word DONE.",
        list.join("\n")
    )
}

pub struct Claude {
    child: Child,
    events: Arc<Mutex<Vec<Value>>>,
    reader: Option<JoinHandle<()>>,
    stderr: PathBuf,
    started: Instant,
}

impl Claude {
    pub fn start(live: &Live, prompt: &str) -> Claude {
        let root = live.root();
        let n = {
            let mut n = 1;
            while root.join(format!("claude-{n}.jsonl")).exists() {
                n += 1;
            }
            n
        };
        let config = root.join(format!("mcp-{n}.json"));
        let mcp = json!({"mcpServers": {SERVER: {
            "command": bin("hypr-computer-shim"),
            "args": [],
            "env": {"XDG_RUNTIME_DIR": live.runtime_dir()},
        }}});
        fs::write(&config, mcp.to_string()).unwrap();
        let program = std::env::var_os("HC_LIVE_CLAUDE").unwrap_or_else(|| "claude".into());
        let model = std::env::var("HC_LIVE_MODEL").unwrap_or_else(|_| "haiku".to_owned());
        let raw = root.join(format!("claude-{n}.jsonl"));
        let stderr = root.join(format!("claude-{n}.err"));
        let mut cmd = Command::new(&program);
        cmd.arg("-p")
            .arg(prompt)
            .args(["--model", &model])
            .arg("--mcp-config")
            .arg(&config)
            .args([
                "--strict-mcp-config",
                "--allowedTools",
                &format!("mcp__{SERVER}"),
                "--setting-sources",
                "project",
                "--no-session-persistence",
                "--output-format",
                "stream-json",
                "--verbose",
            ])
            .current_dir(live.cwd())
            .env_clear();
        for k in PASSED_ON {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        cmd.env("XDG_RUNTIME_DIR", live.runtime_dir())
            .env("LANG", "C.UTF-8")
            .env("TERM", "dumb")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            // Its own process group, so that it and everything it started
            // (the shim) can be killed together.
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr).unwrap());
        let mut child = cmd.spawn().unwrap_or_else(|e| {
            panic!(
                "can't run Claude Code ({}): {e}. Set HC_LIVE_CLAUDE to its program.",
                PathBuf::from(&program).display()
            )
        });
        let stdout = child.stdout.take().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let reader = thread::spawn(move || {
            let mut file = fs::File::create(&raw).unwrap();
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let _ = writeln!(file, "{line}");
                if let Ok(event) = serde_json::from_str::<Value>(&line) {
                    seen.lock().unwrap().push(event);
                }
            }
        });
        Claude {
            child,
            events,
            reader: Some(reader),
            stderr,
            started: Instant::now(),
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// What it has done so far.
    pub fn transcript(&self) -> Transcript {
        Transcript {
            events: self.events.lock().unwrap().clone(),
            stderr: fs::read_to_string(&self.stderr).unwrap_or_default(),
        }
    }

    pub fn has_exited(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }

    /// Waits until `cond` holds of what it has done; fails if it doesn't
    /// within `timeout`, or Claude Code ends first.
    #[track_caller]
    pub fn wait_until(
        &mut self,
        what: &str,
        timeout: Duration,
        cond: impl Fn(&Transcript) -> bool,
    ) -> Transcript {
        let end = Instant::now() + timeout;
        loop {
            let exited = self.has_exited();
            if exited && let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
            let t = self.transcript();
            if cond(&t) {
                return t;
            }
            assert!(
                !exited,
                "Claude Code ended before {what}:\n{}",
                t.describe()
            );
            assert!(
                Instant::now() < end,
                "Claude Code didn't get to {what} within {timeout:?}:\n{}",
                t.describe()
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits for it to end, within [`run_time`] of its start, and returns
    /// what it did.
    #[track_caller]
    pub fn finish(mut self) -> Transcript {
        let end = self.started + run_time();
        while !self.has_exited() {
            if Instant::now() >= end {
                let t = self.transcript();
                panic!(
                    "Claude Code didn't finish within {:?}:\n{}",
                    run_time(),
                    t.describe()
                );
            }
            thread::sleep(Duration::from_millis(100));
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let t = self.transcript();
        assert!(
            t.final_event().is_some(),
            "Claude Code exited without a result:\n{}",
            t.describe()
        );
        t
    }

    /// Kills Claude Code itself with SIGKILL, as when the agent crashes:
    /// what it started is left to notice.
    pub fn kill_9(&mut self) {
        let _ = Command::new("kill")
            .args(["-KILL", &self.child.id().to_string()])
            .status();
        let _ = self.child.wait();
    }
}

impl Drop for Claude {
    fn drop(&mut self) {
        // The whole group: Claude Code and the shim it started.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.child.id())])
            .stderr(Stdio::null())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One call Claude Code made to a hypr-computer tool.
#[derive(Clone, Debug)]
pub struct Call {
    /// The tool, without the `mcp__hypr-computer__` prefix.
    pub tool: String,
    pub input: Value,
    /// Whether its result has come back yet.
    pub answered: bool,
    pub is_error: bool,
    /// The text blocks of its result.
    pub text: String,
    /// How many images its result had.
    pub images: usize,
}

impl Call {
    pub fn ok(&self) -> bool {
        self.answered && !self.is_error
    }

    /// Whether the daemon said the screen is still starting: the call is
    /// made again, so it doesn't count.
    pub fn still_starting(&self) -> bool {
        self.is_error && self.text.contains("still starting")
    }
}

/// What a Claude Code run did, from its `stream-json` events.
#[derive(Clone, Debug)]
pub struct Transcript {
    pub events: Vec<Value>,
    pub stderr: String,
}

impl Transcript {
    /// Its calls to hypr-computer's tools, in order; those to other tools
    /// are left out.
    pub fn calls(&self) -> Vec<Call> {
        let prefix = format!("mcp__{SERVER}__");
        let mut calls: Vec<(String, Call)> = Vec::new();
        for event in &self.events {
            let Some(content) = event["message"]["content"].as_array() else {
                continue;
            };
            for block in content {
                match block["type"].as_str() {
                    Some("tool_use") => {
                        let name = block["name"].as_str().unwrap_or_default();
                        if let Some(tool) = name.strip_prefix(&prefix) {
                            calls.push((
                                block["id"].as_str().unwrap_or_default().to_owned(),
                                Call {
                                    tool: tool.to_owned(),
                                    input: block["input"].clone(),
                                    answered: false,
                                    is_error: false,
                                    text: String::new(),
                                    images: 0,
                                },
                            ));
                        }
                    }
                    Some("tool_result") => {
                        let id = block["tool_use_id"].as_str().unwrap_or_default();
                        if let Some((_, call)) = calls.iter_mut().find(|(i, _)| i == id) {
                            call.answered = true;
                            call.is_error = block["is_error"] == json!(true);
                            match &block["content"] {
                                Value::String(s) => call.text = s.clone(),
                                Value::Array(parts) => {
                                    let mut texts = Vec::new();
                                    for p in parts {
                                        match p["type"].as_str() {
                                            Some("text") => {
                                                texts.push(p["text"].as_str().unwrap_or_default())
                                            }
                                            Some("image") => call.images += 1,
                                            _ => {}
                                        }
                                    }
                                    call.text = texts.join("\n");
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        calls.into_iter().map(|(_, c)| c).collect()
    }

    /// Its calls of `tool` that count: those the daemon didn't send back
    /// because the screen was still starting.
    pub fn calls_of(&self, tool: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.tool == tool && !c.still_starting())
            .collect()
    }

    /// The one call of `tool` that counts; fails unless there is exactly one.
    #[track_caller]
    pub fn only(&self, tool: &str) -> Call {
        let calls = self.calls_of(tool);
        assert!(
            calls.len() == 1,
            "Claude Code was to call {tool} once, and called it {} times:\n{}",
            calls.len(),
            self.describe()
        );
        calls[0].clone()
    }

    /// The `result` event it ends with.
    pub fn final_event(&self) -> Option<&Value> {
        self.events.iter().rev().find(|e| e["type"] == "result")
    }

    /// Every call and its result, one per line, and how it ended: for
    /// failure messages.
    pub fn describe(&self) -> String {
        let mut out = String::from("Claude Code's calls:\n");
        for c in self.calls() {
            let state = if !c.answered {
                "(no answer yet)".to_owned()
            } else if c.is_error {
                "ERROR".to_owned()
            } else {
                format!("ok, {} image(s)", c.images)
            };
            let text: String = c.text.chars().take(300).collect();
            out.push_str(&format!("  {} {} -> {state}: {text}\n", c.tool, c.input));
        }
        match self.final_event() {
            Some(e) => out.push_str(&format!(
                "it ended: {} {}\n",
                e["subtype"],
                e["result"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(300)
                    .collect::<String>()
            )),
            None => out.push_str("it hasn't ended\n"),
        }
        if !self.stderr.trim().is_empty() {
            out.push_str(&format!("its stderr:\n{}\n", self.stderr.trim()));
        }
        out
    }
}
