//! #170-2: interrupting an install. A full disk (the `diskfull` fake as `cp`
//! and `install`), a signal from the fake `systemctl` at a chosen call, or a
//! SIGINT the moment the lib dir changes; and a v0.8 install to cut over
//! from. Interface: tests/install/README.md, "170-2".

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::spec40::install::{INSTALL_TIMEOUT, make_profiles};
use crate::spec40::{Lab, Ran, repo, write_script};
use crate::support::wait_exit;

/// What a test compares: the home but `~/.cache` and `~/.local/state`.
pub const SKIP: [&str; 2] = [".cache", ".local/state"];

/// Puts the full-disk fake on PATH as `cp` and `install`.
pub fn disk_fakes(lab: &Lab) {
    lab.fake("cp", "diskfull");
    lab.fake("install", "diskfull");
}

/// The copy after the first `n` copies into ~/.local/lib fails, disk full.
pub fn disk_full_after(lab: &Lab, n: u32) {
    fs::write(lab.state().join("disk-full-after"), n.to_string()).unwrap();
}

/// Whether the full disk was hit.
#[track_caller]
pub fn assert_disk_full_hit(lab: &Lab, ran: &Ran) {
    assert!(
        lab.log("cp.log")
            .iter()
            .any(|l| l.starts_with("disk full at")),
        "the full disk was never hit: the installer must put files in ~/.local/lib with cp or install\ncp.log:\n{}\n{}",
        lab.log("cp.log").join("\n"),
        ran.said()
    );
}

/// The fake systemctl sends `signal` to the installer's group at the first
/// `verb` call by a program whose command line has `word`.
pub fn interrupt_at(lab: &Lab, verb: &str, signal: &str, word: &str) {
    fs::write(
        lab.state().join("systemctl-interrupt"),
        format!("{verb} {signal} {word}\n"),
    )
    .unwrap();
}

#[track_caller]
pub fn assert_interrupted(lab: &Lab, ran: &Ran) {
    assert!(
        !lab.log("interrupts.log").is_empty(),
        "the interrupt never fired (the installer must run its self-check, `hypr-computer check`)\n{}",
        ran.said()
    );
}

/// Runs `cmd` in its own process group, as a terminal runs a command.
pub fn run_in_group(lab: &Lab, mut cmd: Command) -> Ran {
    cmd.process_group(0);
    lab.run(cmd, INSTALL_TIMEOUT)
}

/// `bash <script> ARGS...` in the installer's environment.
pub fn bash(lab: &Lab, script: &Path, args: &[&str]) -> Command {
    let mut cmd = lab.installer_command(Path::new("bash"));
    cmd.arg(script).args(args);
    cmd
}

/// Each entry of `dir`: name, inode, size.
fn listing(dir: &Path) -> Vec<(String, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let mut out: Vec<_> = fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .filter_map(|e| {
                    let m = e.metadata().ok()?;
                    Some((
                        e.file_name().to_string_lossy().into_owned(),
                        m.ino(),
                        m.size(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Runs `cmd` in its own process group and sends the group SIGINT the
/// moment anything in `watch` changes (or appears). Returns how it ended and
/// whether the signal was sent.
pub fn run_interrupted_on_change(lab: &Lab, mut cmd: Command, watch: &Path) -> (Ran, bool) {
    let out = lab.env.path("watched.out");
    let err = lab.env.path("watched.err");
    let start = listing(watch);
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&out).unwrap())
        .stderr(fs::File::create(&err).unwrap())
        .spawn()
        .unwrap();
    let pgid = child.id();
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let mut sent = false;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break Some(status);
        }
        if Instant::now() > deadline {
            break None;
        }
        if !sent && listing(watch) != start {
            let _ = Command::new("kill")
                .args(["-INT", "--", &format!("-{pgid}")])
                .status();
            sent = true;
        }
        std::thread::sleep(Duration::from_micros(500));
    };
    let status = match status {
        Some(s) => Some(s),
        None => {
            let _ = child.kill();
            wait_exit(&mut child, Duration::from_secs(5))
        }
    };
    let ran = Ran {
        code: status.and_then(|s| s.code()),
        stdout: fs::read_to_string(&out).unwrap_or_default(),
        stderr: fs::read_to_string(&err).unwrap_or_default(),
    };
    (ran, sent)
}

/// Runs `cmd` in its own process group and sends the group SIGINT the
/// first time `now` holds (polled every half millisecond). Returns how it
/// ended and whether the signal was sent.
pub fn run_interrupted_when(lab: &Lab, mut cmd: Command, now: impl Fn() -> bool) -> (Ran, bool) {
    let out = lab.env.path("watched.out");
    let err = lab.env.path("watched.err");
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&out).unwrap())
        .stderr(fs::File::create(&err).unwrap())
        .spawn()
        .unwrap();
    let pgid = child.id();
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let mut sent = false;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break Some(status);
        }
        if Instant::now() > deadline {
            break None;
        }
        if !sent && now() {
            let _ = Command::new("kill")
                .args(["-INT", "--", &format!("-{pgid}")])
                .status();
            sent = true;
        }
        std::thread::sleep(Duration::from_micros(500));
    };
    let status = match status {
        Some(s) => Some(s),
        None => {
            let _ = child.kill();
            wait_exit(&mut child, Duration::from_secs(5))
        }
    };
    let ran = Ran {
        code: status.and_then(|s| s.code()),
        stdout: fs::read_to_string(&out).unwrap_or_default(),
        stderr: fs::read_to_string(&err).unwrap_or_default(),
    };
    (ran, sent)
}

/// The inode of each file in ~/.local/lib/hypr-computer when the fake
/// systemctl sent its signal, by name.
pub fn inodes_at_interrupt(lab: &Lab) -> Vec<(String, u64)> {
    fs::read_to_string(lab.state().join("interrupt-inodes"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (inode, name) = l.split_once(' ')?;
            Some((name.to_owned(), inode.parse().ok()?))
        })
        .collect()
}

/// The inode of each file in `dir` now, by name.
pub fn inodes(dir: &Path) -> Vec<(String, u64)> {
    listing(dir).into_iter().map(|(n, i, _)| (n, i)).collect()
}

/// A v0.8 (Python) install as v0.8's installer left it: its folder at
/// `~/.local/share/hypr-computer` with `server.py`, `bin/hypr-computer`,
/// `.claude-plugin/plugin.json` (0.8.0) and saved profiles inside, the
/// command linked in ~/.local/bin, and claude and gemini registered to it.
pub fn v08(lab: &Lab) {
    let dir = lab.data_dir();
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
    fs::write(dir.join("server.py"), "# hypr-computer 0.8.0 (Python)\n").unwrap();
    fs::write(dir.join("install.sh"), "echo v0.8 installer\nexit 1\n").unwrap();
    write_script(
        &dir.join("bin/hypr-computer"),
        "#!/bin/sh\n[ \"$1\" = version ] && { echo 0.8.0; exit 0; }\nexit 1\n",
    );
    fs::write(
        dir.join(".claude-plugin/plugin.json"),
        json!({"name": "hypr-computer", "version": "0.8.0"}).to_string(),
    )
    .unwrap();
    make_profiles(&dir.join("profiles"));
    std::os::unix::fs::symlink(
        dir.join("bin/hypr-computer"),
        lab.home().join(".local/bin/hypr-computer"),
    )
    .unwrap();
    let server = dir.join("server.py").to_string_lossy().into_owned();
    fs::write(lab.home().join(".claude.json"), "{}").unwrap();
    lab.claude_add(
        "hypr-computer",
        &["uv", "run", "--quiet", "--script", &server],
    );
    fs::create_dir_all(lab.home().join(".gemini")).unwrap();
    fs::write(
        lab.gemini_config(),
        json!({"theme": "Dracula", "mcpServers": {
            "other": {"command": "other-mcp"},
            "hypr-computer": {"command": "uv", "args": ["run", "--quiet", "--script", server]}}})
        .to_string(),
    )
    .unwrap();
}

/// What v0.8's installer does before it hands over on its download fallback:
/// moves its folder to `<dir>.prev` (profiles and all) and unpacks v1.0.0's
/// tree in `<dir>`. Returns the command it then `exec`s: v1.0's
/// `install.sh --update --dir=<dir> --no-system --from=prev-dir`.
pub fn v08_hands_over_prev_dir(lab: &Lab) -> Command {
    let dir = lab.data_dir();
    let prev = PathBuf::from(format!("{}.prev", dir.display()));
    fs::rename(&dir, &prev).unwrap();
    fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
    fs::write(
        dir.join(".claude-plugin/plugin.json"),
        json!({"name": "hypr-computer", "version": "1.0.0"}).to_string(),
    )
    .unwrap();
    fs::copy(repo().join("install.sh"), dir.join("install.sh")).unwrap();
    fs::write(dir.join("README.md"), "hypr-computer 1.0.0\n").unwrap();
    let dir_arg = format!("--dir={}", dir.display());
    bash(
        lab,
        &dir.join("install.sh"),
        &["--update", &dir_arg, "--no-system", "--from=prev-dir"],
    )
}

#[track_caller]
pub fn assert_says_restored(ran: &Ran) {
    assert!(
        ran.lines()
            .iter()
            .any(|l| l.to_lowercase().contains("restored")),
        "it says the previous version was restored\n{}",
        ran.said()
    );
}
