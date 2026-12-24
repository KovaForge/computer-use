//! Helpers for the black-box tests of #40 (the v1.0.0 cutover), written from
//! the spec by an independent test agent. The interface they assume is in
//! `tests/install/README.md`; the fakes they put first on `PATH` are in
//! `tests/install/fakes/`.
//!
//! Each test gets a throwaway home and runtime dir (`support::Env`), a
//! `fakebin` dir with the fakes, and `$HC_FAKE_STATE` where the fakes keep
//! their logs and state. No root, real systemd, agent client or desktop is
//! reached. Every process a fake started is killed when the `Lab` drops.
#![allow(dead_code)]

use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::support::{self, Env, wait_exit};

pub mod install;

/// The four binaries of an install.
pub const BINARIES: [&str; 4] = [
    "hypr-computer",
    "hypr-computer-daemon",
    "hypr-computer-shim",
    "hypr-computer-screen",
];

/// How long `hypr-computer check` may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// Chromium-family browsers, as the daemon looks for them.
pub const BROWSERS: [&str; 9] = [
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "brave",
    "brave-browser",
    "microsoft-edge",
    "microsoft-edge-stable",
    "vivaldi",
];

/// The repo's root.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// `tests/install/fakes`.
pub fn fakes() -> PathBuf {
    repo().join("tests/install/fakes")
}

/// The dir holding this workspace's built binaries.
pub fn built() -> PathBuf {
    for name in BINARIES {
        assert!(support::bin(name).is_file(), "{name} wasn't built");
    }
    support::daemon_bin().parent().unwrap().to_path_buf()
}

/// What a program printed, and how it ended.
#[derive(Debug)]
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    pub fn said(&self) -> String {
        format!(
            "exit {:?}\nstdout:\n{}\nstderr:\n{}",
            self.code, self.stdout, self.stderr
        )
    }

    #[track_caller]
    pub fn assert_ok(&self, what: &str) {
        assert!(self.success(), "{what} failed\n{}", self.said());
    }

    /// The non-empty lines of stdout and stderr together.
    pub fn lines(&self) -> Vec<String> {
        self.stdout
            .lines()
            .chain(self.stderr.lines())
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect()
    }

    /// The self-check's lines that start with `kind` (`PASS`, `WARN`, `FAIL`).
    pub fn checks(&self, kind: &str) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|l| l.starts_with(&format!("{kind} ")))
            .collect()
    }
}

/// A throwaway machine.
pub struct Lab {
    pub env: Env,
}

impl Lab {
    pub fn new() -> Self {
        let env = Env::new();
        let lab = Lab { env };
        fs::create_dir(lab.fakebin()).unwrap();
        fs::create_dir(lab.state()).unwrap();
        lab.fake("systemctl", "systemctl");
        for name in [
            "sudo", "pacman", "python3", "python", "pip", "cargo", "rustc", "rustup",
        ] {
            lab.fake(name, "forbidden");
        }
        lab
    }

    pub fn home(&self) -> PathBuf {
        self.env.path("home")
    }

    pub fn fakebin(&self) -> PathBuf {
        self.env.path("fakebin")
    }

    /// `$HC_FAKE_STATE`.
    pub fn state(&self) -> PathBuf {
        self.env.path("fake-state")
    }

    /// Puts fake `source` (a file in tests/install/fakes) on PATH as `name`.
    pub fn fake(&self, name: &str, source: &str) {
        let to = self.fakebin().join(name);
        fs::copy(fakes().join(source), &to).unwrap();
        fs::set_permissions(&to, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Puts a script on PATH as `name`.
    pub fn script(&self, name: &str, text: &str) {
        write_script(&self.fakebin().join(name), text);
    }

    /// `PATH`: the fakes, then the real PATH.
    pub fn path(&self) -> String {
        format!(
            "{}:{}",
            self.fakebin().display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    /// `PATH`: the fakes, then a copy of the real PATH (as symlinks) with
    /// none of `names` in it.
    pub fn path_without(&self, names: &[&str]) -> String {
        let dir = self.env.path("realbin");
        let _ = fs::create_dir(&dir);
        for p in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            let Ok(entries) = fs::read_dir(&p) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name();
                let to = dir.join(&name);
                if names.iter().any(|n| name == **n) || to.symlink_metadata().is_ok() {
                    continue;
                }
                let _ = std::os::unix::fs::symlink(e.path(), to);
            }
        }
        format!("{}:{}", self.fakebin().display(), dir.display())
    }

    /// A command as the user runs it: this lab's home, runtime dir, fakes.
    pub fn command(&self, program: &Path) -> Command {
        let mut cmd = self.env.command(program);
        cmd.env("PATH", self.path())
            .env("HC_FAKE_STATE", self.state())
            .current_dir(self.home());
        cmd
    }

    /// Runs `cmd` to its end, or kills it after `timeout`.
    pub fn run(&self, mut cmd: Command, timeout: Duration) -> Ran {
        let out = self.env.path("run.out");
        let err = self.env.path("run.err");
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out).unwrap())
            .stderr(fs::File::create(&err).unwrap())
            .spawn()
            .unwrap();
        let status = wait_exit(&mut child, timeout);
        if status.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let read = |p: &Path| {
            let mut s = String::new();
            if let Ok(mut f) = fs::File::open(p) {
                let _ = f.read_to_string(&mut s);
            }
            s
        };
        let ran = Ran {
            code: status.and_then(|s| s.code()),
            stdout: read(&out),
            stderr: read(&err),
        };
        assert!(
            status.is_some(),
            "{cmd:?} didn't finish in {timeout:?}\n{}",
            ran.said()
        );
        ran
    }

    /// `systemctl --user enable --now hypr-computer.socket`, as an install
    /// leaves it.
    pub fn activate_socket(&self) {
        let mut cmd = self.command(&self.fakebin().join("systemctl"));
        cmd.args(["--user", "enable", "--now", "hypr-computer.socket"]);
        self.run(cmd, Duration::from_secs(20))
            .assert_ok("systemctl enable");
    }

    /// Lines a fake recorded in `$HC_FAKE_STATE/<log>`.
    pub fn log(&self, log: &str) -> Vec<String> {
        fs::read_to_string(self.state().join(log))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Every call of a program that must not run.
    pub fn forbidden_calls(&self) -> Vec<String> {
        self.log("forbidden.log")
    }

    /// A dir holding copies of the built binaries, as an install has them:
    /// `missing` left out, each of `broken` replaced by a program that exits
    /// 1 at once.
    pub fn binaries(&self, name: &str, missing: &[&str], broken: &[&str]) -> PathBuf {
        let dir = self.env.path(name);
        fs::create_dir_all(&dir).unwrap();
        for bin in BINARIES {
            if missing.contains(&bin) {
                continue;
            }
            let to = dir.join(bin);
            if broken.contains(&bin) {
                write_script(&to, "#!/bin/sh\necho broken >&2\nexit 1\n");
            } else {
                fs::copy(built().join(bin), &to).unwrap();
                fs::set_permissions(&to, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        dir
    }

    /// Pids of live processes whose executable is under `dir`.
    pub fn processes_under(&self, dir: &Path) -> Vec<u32> {
        let mut pids = Vec::new();
        for e in fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if let Ok(exe) = fs::read_link(e.path().join("exe"))
                && exe.starts_with(dir)
            {
                pids.push(pid);
            }
        }
        pids
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for pid in self.log("daemon.pids") {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
        let root = self.env.path("");
        for pid in self.processes_under(&root) {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }
}

pub fn write_script(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// `hypr-computer check`, run as `program` (the CLI, or a link to it).
pub fn check(lab: &Lab, program: &Path, path: &str) -> Ran {
    let mut cmd = lab.command(program);
    cmd.env("PATH", path).arg("check");
    lab.run(cmd, CHECK_TIMEOUT)
}

/// The workspace's version, `[workspace.package] version` in rust/Cargo.toml.
pub fn workspace_version() -> String {
    let text = fs::read_to_string(repo().join("rust/Cargo.toml")).unwrap();
    let doc: toml::Table = text.parse().unwrap();
    doc["workspace"]["package"]["version"]
        .as_str()
        .unwrap()
        .to_owned()
}
