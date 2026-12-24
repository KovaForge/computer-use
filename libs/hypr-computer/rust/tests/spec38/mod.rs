//! Helpers for the black-box tests of #38 ("GPU rendering"), written from
//! the spec by an independent test agent.
//!
//! The tests drive the real screen program, `hypr-computer-screen`, over its
//! stdin and stdout as the daemon does (the format in `screen::protocol`),
//! and the real daemon and shim as an agent does, each test in a throwaway
//! home and runtime dir with a cleared environment.
//!
//! # The interface these tests assume
//!
//! **The switch.** The screen program reads two variables when it starts.
//! The daemon passes its own environment on to the screens it starts, so
//! setting them on the daemon (its systemd unit, say) sets them for every
//! agent's screen.
//!
//! - `HYPR_COMPUTER_RENDERER`: `auto`, `gles` or `pixman`. Unset or empty
//!   means `auto`.
//!   - `pixman`: render in software.
//!   - `gles`: render with OpenGL ES on the render node. If that node isn't
//!     usable, the screen doesn't start: it exits with a failure before it
//!     says `ready`, and its stderr names the node and why. Forcing the GPU
//!     never falls back, so a test or a user who asks for it knows they got
//!     it.
//!   - `auto`: GLES if the render node is usable, else pixman.
//!   - Anything else: the screen doesn't start; its stderr names the value
//!     and the three it takes.
//! - `HYPR_COMPUTER_RENDER_NODE`: the render node GLES uses. Unset or empty
//!   means the first `/dev/dri/renderD*` by name. A path that doesn't exist,
//!   can't be opened, isn't a DRM device, or on which GLES can't be set up
//!   is unusable.
//!
//! **The report.** Before it says `ready`, the screen writes one line to its
//! stderr (which the daemon passes to its own, so the journal has it) saying
//! how it renders, starting `hypr-computer-screen: renderer `:
//!
//! - `hypr-computer-screen: renderer gles on <node>`, or
//! - `hypr-computer-screen: renderer pixman (<why>)`, where `<why>` is the
//!   reason it isn't GLES: that it was asked for (`HYPR_COMPUTER_RENDERER=
//!   pixman`), that there is no render node, or that GLES was unusable on
//!   `<node>`, with the node's path and the error.
//!
//! And the screen's `status` reply gains a seventh field, after `refused`:
//! the renderer, `gles` or `pixman`:
//!
//! `status <windows> <commits> <idle> <unread> <front> <refused> <renderer>`
//!
//! Fields a later change adds go after it (#38's linux-dmabuf counter is the
//! eighth), so these tests read the fields by position and allow more.
//!
//! **Pictures.** On either renderer a screenshot is the screen top row first,
//! with the apps' exact colours, and the live view shows the same.
//!
//! **linux-dmabuf.** On GLES the screen offers apps `zwp_linux_dmabuf_v1`
//! (version 3 or later), so GPU-accelerated apps hand it GPU buffers instead
//! of copying their pictures through shared memory: at least XRGB8888 on the
//! render node it renders on, with modifiers it can import (a version-3 bind
//! gets them as `modifier` events). On pixman it doesn't offer it at all. The
//! status's eighth field counts the commits that attached a dmabuf buffer
//! (shared-memory commits don't count):
//!
//! `status <windows> <commits> <idle> <unread> <front> <refused> <renderer> <dmabuf commits>`
//!
//! The tests' GPU client is `hc-test-app --dmabuf <render node>`, which
//! allocates its buffers with GBM and fills them through a CPU mapping, so
//! the colours are exact; and Chromium, the agent's browser, which on the
//! GPU path composites on the GPU and shares its frames this way.
//!
//! # Where the GPU legs run
//!
//! A test of the GPU path runs when the machine has a render node
//! (`/dev/dri/renderD*`) or `HC_REQUIRE_GPU=1` is set (the verifier sets it
//! on the Apple Silicon Linux test machine), and then a missing or broken GPU
//! path fails it: it forces `gles`, which can't fall back. Elsewhere it
//! prints that it didn't run and passes. CI's runners have no `/dev/dri`, so
//! CI (once its workflows are back on) runs the software and fallback legs
//! only: forced pixman, a bad render node under `auto`, `auto` with no
//! render node, the refusals of forced `gles` on a bad node and of an
//! unknown renderer, and pixman not offering linux-dmabuf. Everything on the
//! GPU is proven on the GPU test machine with `HC_REQUIRE_GPU=1`, and the
//! suites on both paths with `HC_TEST_RENDERER` (`spec38/renderer.rs`).

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::support::{self, Daemon, Env, Image, TIMEOUT};

pub const RENDERER: &str = "HYPR_COMPUTER_RENDERER";
pub const RENDER_NODE: &str = "HYPR_COMPUTER_RENDER_NODE";

/// The start of the screen's line about its renderer.
pub const REPORT: &str = "hypr-computer-screen: renderer ";

pub const RED: [u8; 3] = [0xd0, 0x20, 0x20];
pub const BLUE: [u8; 3] = [0x20, 0x40, 0xd0];

/// The render nodes this machine has, by name.
pub fn render_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = fs::read_dir("/dev/dri")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    nodes.sort();
    nodes
}

/// Whether the GPU path must work here: a render node exists, or the
/// verifier said so.
pub fn gpu_expected() -> bool {
    std::env::var("HC_REQUIRE_GPU").is_ok_and(|v| v == "1") || !render_nodes().is_empty()
}

/// Whether to run the GPU leg `test`; says so when it doesn't.
pub fn gpu_leg(test: &str) -> bool {
    let run = gpu_expected();
    if !run {
        eprintln!(
            "{test}: not run here: no /dev/dri/renderD* and HC_REQUIRE_GPU isn't 1 \
             (the GPU legs run on the GPU test machine)"
        );
    }
    run
}

/// A file that is no GPU, for `HYPR_COMPUTER_RENDER_NODE`.
pub fn not_a_gpu(env: &Env) -> PathBuf {
    let path = env.path("not-a-gpu");
    fs::write(&path, "this is a plain file, not a DRM render node\n").unwrap();
    path
}

/// The screen's line about its renderer in `text` (its stderr, or the
/// daemon's log), if there is one.
pub fn report_in(text: &str) -> Option<String> {
    text.lines()
        .find(|l| l.contains(REPORT))
        .map(|l| l[l.find(REPORT).unwrap()..].to_owned())
}

/// Asserts every pixel of `shot` is `top` in its top half and `bottom` in
/// its bottom half: the app, full size, the right way up, exact colours.
pub fn assert_halves(shot: &Image, top: [u8; 3], bottom: [u8; 3], what: &str) {
    assert_eq!((shot.width, shot.height), (1280, 800), "{what}: size");
    let mut wrong = 0;
    let mut first = None;
    for y in 0..shot.height {
        let want = if y < shot.height / 2 { top } else { bottom };
        for x in 0..shot.width {
            let got = shot.pixel(x, y);
            if got != want {
                wrong += 1;
                first.get_or_insert((x, y, got, want));
            }
        }
    }
    if let Some((x, y, got, want)) = first {
        panic!(
            "{what}: {wrong} pixels aren't the app's colours; the first, at {x},{y}, \
             is {got:?}, not {want:?} (top {top:?} over bottom {bottom:?})"
        );
    }
}

/// A daemon whose screens get `vars`.
pub fn daemon_with(env: &Env, vars: &[(&str, &Path)]) -> Daemon {
    let mut cmd = env.command(&support::daemon_bin());
    for (name, value) in vars {
        cmd.env(name, value);
    }
    Daemon::spawn(env, cmd, "daemon.log")
}

/// How a screen started straight from its program ended up.
pub enum Started {
    Up(Screen),
    /// It exited before it said `ready`.
    Exited {
        success: bool,
        stderr: String,
    },
}

impl Started {
    pub fn up(self) -> Screen {
        match self {
            Started::Up(screen) => screen,
            Started::Exited { success, stderr } => panic!(
                "the screen exited before it was ready (success: {success}); its stderr:\n{stderr}"
            ),
        }
    }
}

/// The screen program, run straight as the daemon runs it, without a
/// desktop: its Wayland socket in `env`, its stderr in a file.
pub struct Screen {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pub socket: PathBuf,
    stderr: PathBuf,
}

impl Screen {
    /// Starts a screen called `name` with `vars` in its environment (and
    /// nothing else from the caller's but PATH), and waits until it says
    /// `ready` or exits.
    pub fn start(env: &Env, name: &str, vars: &[(&str, &Path)]) -> Started {
        let socket = env.path(&format!("{name}.wayland"));
        let stderr = env.path(&format!("{name}.stderr"));
        let mut cmd = Command::new(support::bin("hypr-computer-screen"));
        cmd.arg(&socket)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", env.path("home"))
            .env("XDG_RUNTIME_DIR", env.runtime_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr).unwrap());
        for (var, value) in vars {
            cmd.env(var, value);
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        // The first line, or the end of output if it exits first.
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut line = String::new();
            let _ = stdout.read_line(&mut line);
            let _ = tx.send(line);
            stdout
        });
        let line = rx.recv_timeout(TIMEOUT).unwrap_or_else(|_| {
            let _ = child.kill();
            panic!("the screen neither said ready nor exited in {TIMEOUT:?}")
        });
        let stdout = reader.join().unwrap();
        if line == "ready\n" {
            return Started::Up(Screen {
                child,
                stdin,
                stdout,
                socket,
                stderr,
            });
        }
        let status = support::wait_exit(&mut child, TIMEOUT).unwrap_or_else(|| {
            let _ = child.kill();
            panic!("the screen said {line:?} instead of ready, and didn't exit")
        });
        Started::Exited {
            success: status.success(),
            stderr: fs::read_to_string(&stderr).unwrap_or_default(),
        }
    }

    /// What the screen has written to its stderr so far.
    pub fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    fn ask(&mut self, request: &str) -> String {
        self.stdin.write_all(request.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        line
    }

    /// The fields of the screen's `status` reply, after the word `status`.
    pub fn status(&mut self) -> Vec<String> {
        let line = self.ask("status\n");
        let fields: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        assert_eq!(
            fields.first().map(String::as_str),
            Some("status"),
            "not a status reply: {line:?}"
        );
        fields[1..].to_vec()
    }

    /// The renderer the screen's status reports: its seventh field.
    pub fn renderer(&mut self) -> String {
        let status = self.status();
        status.get(6).cloned().unwrap_or_else(|| {
            panic!(
                "the screen's status has no renderer (a seventh field, gles or pixman): {status:?}"
            )
        })
    }

    /// How many commits attached a dmabuf buffer: the status's eighth field.
    pub fn dmabuf_commits(&mut self) -> u64 {
        let status = self.status();
        status
            .get(7)
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| {
                panic!(
                    "the screen's status has no dmabuf commit count (an eighth field): {status:?}"
                )
            })
    }

    /// Asks the screen to click at (x, y), as the daemon does.
    pub fn click(&mut self, x: u32, y: u32) {
        let line = self.ask(&format!("click {x} {y} left 1\n"));
        assert!(line.starts_with("done "), "the click failed: {line:?}");
    }

    /// The whole screen, as the daemon reads it.
    pub fn screenshot(&mut self) -> Image {
        let line = self.ask("screenshot\n");
        let len: usize = line
            .strip_prefix("png ")
            .and_then(|n| n.trim_end().parse().ok())
            .unwrap_or_else(|| panic!("not a png reply: {line:?}"));
        let mut png = vec![0; len];
        self.stdout.read_exact(&mut png).unwrap();
        Image::from_png(&png)
    }

    /// Takes screenshots until `ok` holds for one, for up to `timeout`;
    /// returns the last.
    pub fn screenshot_until(&mut self, timeout: Duration, ok: impl Fn(&Image) -> bool) -> Image {
        let end = Instant::now() + timeout;
        loop {
            let shot = self.screenshot();
            if ok(&shot) || Instant::now() > end {
                return shot;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `hc-test-app --dmabuf <node>` on the Wayland display `socket`, painted
/// `top` over `bottom`. Not waited for: on a screen without linux-dmabuf it
/// exits.
pub struct DmabufApp {
    child: Child,
    pub log: support::app::Log,
}

impl DmabufApp {
    pub fn start(env: &Env, socket: &Path, top: [u8; 3], bottom: [u8; 3], node: &Path) -> Self {
        let log = support::app::Log::new(env);
        let child = env
            .command(&support::app::program())
            .args(support::app::args(top, bottom, &log))
            .arg("--dmabuf")
            .arg(node)
            .env("WAYLAND_DISPLAY", socket)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        DmabufApp { child, log }
    }

    /// Waits for the app to exit; whether it succeeded.
    pub fn wait_exit(&mut self) -> bool {
        support::wait_exit(&mut self.child, TIMEOUT)
            .expect("the app didn't exit")
            .success()
    }
}

impl Drop for DmabufApp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The first render node, which `auto` uses; the GPU legs need one.
pub fn first_render_node() -> PathBuf {
    render_nodes().into_iter().next().unwrap_or_else(|| {
        panic!("the GPU path is required here, but there is no /dev/dri/renderD*")
    })
}

/// The first Chromium-family browser on PATH.
pub fn chromium() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    [
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
    ]
    .iter()
    .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
    .find(|p| p.is_file())
}

/// A program in a process group of its own, killed with all it started when
/// dropped (Chromium starts helpers).
pub struct Group {
    child: Child,
}

impl Group {
    pub fn spawn(mut cmd: Command) -> Group {
        use std::os::unix::process::CommandExt;
        Group {
            child: cmd.process_group(0).spawn().unwrap(),
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.child.id())])
            .status();
        let _ = self.child.wait();
    }
}
