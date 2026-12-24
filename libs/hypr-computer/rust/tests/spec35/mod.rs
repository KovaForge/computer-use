//! Helpers for the black-box tests of #35 ("Developer install: binaries and
//! systemd"), written from the spec by an independent test agent.
//!
//! Each test runs the installer in a throwaway home and runtime dir under
//! /tmp, with a cleared environment and fake `systemctl`, `sudo` and agent
//! CLIs first on `PATH`, so it needs no root and never reaches the user's
//! real systemd, agents or Python install. systemd's part (listening on the
//! socket, starting the service on a connection, starting it again after a
//! crash) is played by the test from the unit files the installer wrote
//! (`systemd.rs`), and `systemd-analyze verify` checks them.
//!
//! # The interface these tests assume
//!
//! **The command.** `scripts/dev-install.sh`, run with `bash` from anywhere,
//! as the user, never with root (it runs no `sudo`). It asks nothing.
//!
//! - `scripts/dev-install.sh --from=DIR` installs the four binaries found in
//!   `DIR`: `hypr-computer`, `hypr-computer-daemon`, `hypr-computer-shim`,
//!   `hypr-computer-screen`. `DIR` is a build's output (`rust/target/release`)
//!   or a downloaded `hypr-computer-linux-<arch>` artifact of the `binaries`
//!   workflow (see `tests/release/check_artifacts.sh`), whose files have lost
//!   their execute bit. Other files in `DIR` are ignored. If one of the four
//!   is missing it fails, says which, and changes nothing.
//! - Without `--from` it downloads the artifact for this machine
//!   (`uname -m`) from the latest successful `binaries` run on main, with
//!   `gh`. (Not tested here: it needs the network.)
//! - `scripts/dev-install.sh --uninstall` removes what it installed (#35's
//!   last PR).
//! - Exit status 0 on success; on failure, non-zero with the reason on stderr.
//!
//! **What it installs.**
//!
//! - The binaries in `~/.local/lib/hypr-computer/`, mode 0755, byte for byte
//!   as built. They sit together, so the daemon finds the screen next to
//!   itself. Nothing goes in `~/.local/bin`: `hypr-computer` there is the
//!   Python version's command until v1.0.0 (#40).
//! - Two systemd user units in `$XDG_CONFIG_HOME/systemd/user/` (or
//!   `~/.config/systemd/user/`): `hypr-computer.socket`, listening on
//!   `%t/hypr-computer/daemon.sock` (the daemon's socket, where the shim
//!   connects) with `SocketMode=0600` and `DirectoryMode=0700`; and
//!   `hypr-computer.service`, the socket's service, whose `ExecStart=` runs
//!   `~/.local/lib/hypr-computer/hypr-computer-daemon` (written out or as
//!   `%h/...`) and whose `Restart=` is `on-failure`, `on-abnormal` or
//!   `always`. The service is a plain one (no `Type=notify`, `forking` or
//!   `oneshot`) and has no `[Install]` section: only the socket starts it.
//! - Then it enables and starts the socket with the `systemctl` on `PATH`,
//!   always with `--user`: `systemctl --user enable --now hypr-computer.socket`
//!   (or `enable`, then `start` or `restart`), with a `daemon-reload` first
//!   if it likes. It never starts, enables or restarts the service itself:
//!   the daemon starts on the first agent connection.
//! - Running it again is safe: with the same binaries it changes nothing;
//!   with new ones it replaces them, even while the daemon runs them.
//! - An MCP client config for the shim (#35's third PR):
//!   `~/.local/lib/hypr-computer/mcp.json`, Claude Code's `--mcp-config`
//!   format, with one server, `hypr-computer-rust`, whose `command` is the
//!   installed shim's absolute path.
//!
//! **What it never touches.** The Python install: `~/.local/share/hypr-computer`,
//! `~/.local/bin/hypr-computer`, every agent's config (`~/.claude.json`,
//! `~/.codex`, opencode, Gemini, Cursor), the runtime dir, other units. It
//! runs no agent CLI, no `uv`, no `sudo`, no `gh` when given `--from`.
#![allow(dead_code)]

pub mod python;
pub mod systemd;
pub mod tree;
pub mod units;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::support::{self, Env, wait_exit};

/// The binaries a developer install puts in place.
pub const BINARIES: [&str; 4] = [
    "hypr-computer",
    "hypr-computer-daemon",
    "hypr-computer-shim",
    "hypr-computer-screen",
];

/// Programs the installer must never run, faked so a call is recorded and
/// fails instead of reaching the machine.
const FORBIDDEN: [&str; 9] = [
    "sudo",
    "claude",
    "codex",
    "opencode",
    "gemini",
    "cursor-agent",
    "uv",
    "gh",
    "hyprctl",
];

/// How long an install may take (it copies debug builds).
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);

/// The installer in this checkout.
pub fn installer() -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev-install.sh");
    assert!(
        path.is_file(),
        "scripts/dev-install.sh is missing: #35's developer install isn't built yet ({})",
        path.display()
    );
    path
}

/// The dir holding this workspace's built binaries (a build's output, as
/// `--from` takes it).
pub fn built() -> PathBuf {
    let daemon = support::daemon_bin();
    // Building them all is `bin`'s job; make sure the CLI and screen are there too.
    for name in BINARIES {
        assert!(support::bin(name).is_file(), "{name} wasn't built");
    }
    daemon.parent().unwrap().to_path_buf()
}

/// What the installer printed, and whether it succeeded.
pub struct Ran {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    #[track_caller]
    pub fn assert_ok(&self, what: &str) {
        assert!(
            self.success,
            "{what} failed\nstdout:\n{}\nstderr:\n{}",
            self.stdout, self.stderr
        );
    }
}

/// A throwaway machine for one test: a home, a runtime dir and fake tools.
pub struct World {
    pub env: Env,
}

impl World {
    pub fn new() -> Self {
        let env = Env::new();
        let fakes = env.path("fakebin");
        fs::create_dir(&fakes).unwrap();
        let systemctl_log = env.path("systemctl.log");
        let forbidden_log = env.path("forbidden.log");
        write_script(
            &fakes.join("systemctl"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
                systemctl_log.display()
            ),
        );
        for name in FORBIDDEN {
            write_script(
                &fakes.join(name),
                &format!(
                    "#!/bin/sh\nprintf '%s\\n' \"{name} $*\" >> '{}'\nexit 1\n",
                    forbidden_log.display()
                ),
            );
        }
        World { env }
    }

    pub fn home(&self) -> PathBuf {
        self.env.path("home")
    }

    /// `~/.local/lib/hypr-computer`.
    pub fn lib_dir(&self) -> PathBuf {
        self.home().join(".local/lib/hypr-computer")
    }

    /// Where an installed binary is.
    pub fn installed(&self, name: &str) -> PathBuf {
        self.lib_dir().join(name)
    }

    /// `~/.config/systemd/user`.
    pub fn units_dir(&self) -> PathBuf {
        self.home().join(".config/systemd/user")
    }

    pub fn socket_unit(&self) -> PathBuf {
        self.units_dir().join("hypr-computer.socket")
    }

    pub fn service_unit(&self) -> PathBuf {
        self.units_dir().join("hypr-computer.service")
    }

    /// Installs this workspace's built binaries.
    pub fn install(&self) -> Ran {
        self.install_from(&built())
    }

    pub fn install_from(&self, dir: &Path) -> Ran {
        self.run(&[&format!("--from={}", dir.display())])
    }

    pub fn uninstall(&self) -> Ran {
        self.run(&["--uninstall"])
    }

    /// Runs `bash scripts/dev-install.sh <args>` as the user would, in their
    /// home, with the fake tools first on `PATH`.
    pub fn run(&self, args: &[&str]) -> Ran {
        let installer = installer();
        let out = self.env.path("installer.out");
        let err = self.env.path("installer.err");
        let path = format!(
            "{}:{}",
            self.env.path("fakebin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut child = self
            .env
            .command(Path::new("bash"))
            .env("PATH", path)
            .arg(&installer)
            .args(args)
            .current_dir(self.home())
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out).unwrap())
            .stderr(fs::File::create(&err).unwrap())
            .spawn()
            .unwrap();
        let status = wait_exit(&mut child, INSTALL_TIMEOUT).unwrap_or_else(|| {
            let _ = child.kill();
            panic!("dev-install.sh {args:?} didn't finish")
        });
        Ran {
            success: status.success(),
            stdout: fs::read_to_string(&out).unwrap_or_default(),
            stderr: fs::read_to_string(&err).unwrap_or_default(),
        }
    }

    /// Every `systemctl` call so far, each as its arguments.
    pub fn systemctl_calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.env.path("systemctl.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.split_whitespace().map(str::to_owned).collect())
            .collect()
    }

    /// Forgets the `systemctl` calls so far.
    pub fn clear_systemctl_calls(&self) {
        let _ = fs::remove_file(self.env.path("systemctl.log"));
    }

    /// Every call of a program the installer must never run.
    pub fn forbidden_calls(&self) -> Vec<String> {
        fs::read_to_string(self.env.path("forbidden.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The installed units.
    pub fn units(&self) -> (units::Unit, units::Unit) {
        (
            units::Unit::read(&self.socket_unit()),
            units::Unit::read(&self.service_unit()),
        )
    }

    /// A command that runs the installed `program` as systemd or an agent
    /// would: only `PATH`, `HOME` and `XDG_RUNTIME_DIR` from the environment.
    pub fn command(&self, program: &Path) -> Command {
        self.env.command(program)
    }
}

/// A copy of the built binaries in a dir of their own, with mode 0644, as
/// a downloaded artifact has them. `tweak` appends a marker to each, so they
/// differ from the built ones but still run.
pub fn artifact(world: &World, name: &str, tweak: bool) -> PathBuf {
    let dir = world.env.path(name);
    fs::create_dir(&dir).unwrap();
    for bin in BINARIES {
        let mut bytes = fs::read(built().join(bin)).unwrap();
        if tweak {
            bytes.extend_from_slice(format!("\n{name}\n").as_bytes());
        }
        let to = dir.join(bin);
        fs::write(&to, bytes).unwrap();
        fs::set_permissions(&to, fs::Permissions::from_mode(0o644)).unwrap();
    }
    dir
}

fn write_script(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
