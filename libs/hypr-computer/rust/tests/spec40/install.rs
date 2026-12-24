//! The v1.0 installer (`install.sh`) in a `Lab`: releases served as `file://`
//! URLs, the fake agent CLIs, and readers for each client's registration.
//! Interface: tests/install/README.md, "Layer 3".

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::{BINARIES, Lab, Ran, repo};

/// How long an install may take.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(240);

/// The clients the installer registers.
pub const CLIENTS: [&str; 5] = ["claude", "codex", "opencode", "gemini", "cursor"];

/// Programs the installer must never run (besides the Lab's).
const FORBIDDEN: [&str; 6] = ["uv", "gh", "codex", "gemini", "opencode", "cursor-agent"];

/// `uname -m`, as the release assets name the arch.
pub fn arch() -> String {
    let out = Command::new("uname").arg("-m").output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The release asset's name for this machine.
pub fn asset_name() -> String {
    format!("hypr-computer-linux-{}.tar.gz", arch())
}

impl Lab {
    /// A lab for the installer: the Lab's fakes plus fake `claude`, `mise`,
    /// `hyprctl`, and the other agent CLIs, `uv` and `gh` as forbidden.
    pub fn for_installer() -> Self {
        let lab = Lab::new();
        lab.fake("claude", "claude");
        lab.fake("mise", "mise");
        lab.fake("hyprctl", "hyprctl");
        for name in FORBIDDEN {
            lab.fake(name, "forbidden");
        }
        fs::create_dir_all(lab.home().join(".local/bin")).unwrap();
        lab
    }

    /// `~/.local/lib/hypr-computer`.
    pub fn lib(&self) -> PathBuf {
        self.home().join(".local/lib/hypr-computer")
    }

    pub fn units(&self) -> PathBuf {
        self.home().join(".config/systemd/user")
    }

    /// The shim's absolute path, as every client must start it.
    pub fn shim(&self) -> String {
        self.lib()
            .join("hypr-computer-shim")
            .to_string_lossy()
            .into_owned()
    }

    /// `~/.local/share/hypr-computer`: the v0.8 install, and the profiles' parent.
    pub fn data_dir(&self) -> PathBuf {
        self.home().join(".local/share/hypr-computer")
    }

    pub fn releases(&self) -> PathBuf {
        self.env.path("releases")
    }

    /// `HYPR_COMPUTER_RELEASES`.
    pub fn releases_url(&self) -> String {
        format!("file://{}", self.releases().display())
    }

    /// Publishes release `tag`: this machine's asset, holding the built
    /// binaries (each of `broken` replaced by one that exits 1; with `tweak`,
    /// marker bytes appended, so they differ from other releases but still
    /// run) and this checkout's `install.sh`. With `latest`, it is also what
    /// `latest/download/` serves. Returns the staged files.
    pub fn publish(&self, tag: &str, broken: &[&str], tweak: bool, latest: bool) -> PathBuf {
        let stage = self.binaries(&format!("stage-{tag}"), &[], broken);
        if tweak {
            for bin in BINARIES {
                if broken.contains(&bin) {
                    continue;
                }
                let p = stage.join(bin);
                let mut bytes = fs::read(&p).unwrap();
                bytes.extend_from_slice(format!("\nrelease {tag}\n").as_bytes());
                fs::write(&p, bytes).unwrap();
            }
        }
        fs::copy(repo().join("install.sh"), stage.join("install.sh")).unwrap();
        let mut dirs = vec![self.releases().join("download").join(tag)];
        if latest {
            dirs.push(self.releases().join("latest/download"));
        }
        for dir in dirs {
            fs::create_dir_all(&dir).unwrap();
            let status = Command::new("tar")
                .arg("-C")
                .arg(&stage)
                .arg("-czf")
                .arg(dir.join(asset_name()))
                .args(BINARIES)
                .arg("install.sh")
                .status()
                .unwrap();
            assert!(status.success());
        }
        stage
    }

    /// Runs `bash <this checkout>/install.sh <args>` as the user would.
    pub fn install(&self, args: &[&str]) -> Ran {
        let mut cmd = self.installer_command(Path::new("bash"));
        cmd.arg(repo().join("install.sh")).args(args);
        self.run(cmd, INSTALL_TIMEOUT)
    }

    /// A command with the installer's environment: the releases' URL, and a
    /// repo URL that leads nowhere, so no test reaches the network.
    pub fn installer_command(&self, program: &Path) -> Command {
        let mut cmd = self.command(program);
        cmd.env("HYPR_COMPUTER_RELEASES", self.releases_url())
            .env(
                "HYPR_COMPUTER_REPO",
                format!("file://{}", self.env.path("no-repo").display()),
            )
            .env("LANG", "C.UTF-8");
        cmd
    }

    /// The claude registration `name`: (scope, command and arguments).
    pub fn claude_server(&self, name: &str) -> Option<(String, Vec<String>)> {
        let text = fs::read_to_string(self.state().join("claude").join(name)).ok()?;
        let mut lines = text.lines().map(str::to_owned);
        let scope = lines.next()?;
        Some((scope, lines.collect()))
    }

    /// Registers `name` with the fake claude, as v0.8's installer did.
    pub fn claude_add(&self, name: &str, command: &[&str]) {
        let mut cmd = self.command(&self.fakebin().join("claude"));
        cmd.args([
            "mcp",
            "add",
            "--transport",
            "stdio",
            "--scope",
            "user",
            name,
            "--",
        ])
        .args(command);
        self.run(cmd, Duration::from_secs(10))
            .assert_ok("claude mcp add");
    }

    pub fn codex_config(&self) -> PathBuf {
        self.home().join(".codex/config.toml")
    }

    pub fn opencode_config(&self) -> PathBuf {
        self.home().join(".config/opencode/opencode.json")
    }

    pub fn gemini_config(&self) -> PathBuf {
        self.home().join(".gemini/settings.json")
    }

    pub fn cursor_config(&self) -> PathBuf {
        self.home().join(".cursor/mcp.json")
    }

    /// The `hypr-computer` entry of `client`'s config, as JSON (codex's TOML
    /// converted), or `None` if it has none.
    pub fn entry(&self, client: &str) -> Option<Value> {
        match client {
            "claude" => self.claude_server("hypr-computer").map(|(scope, cmd)| {
                serde_json::json!({"scope": scope, "command": cmd[0], "args": cmd[1..]})
            }),
            "codex" => {
                let text = fs::read_to_string(self.codex_config()).ok()?;
                let doc: toml::Table = text.parse().unwrap_or_else(|e| {
                    panic!("{} isn't TOML: {e}\n{text}", self.codex_config().display())
                });
                let entry = doc.get("mcp_servers")?.get("hypr-computer")?;
                Some(serde_json::to_value(entry).unwrap())
            }
            "opencode" => {
                let doc = read_json(&self.opencode_config())?;
                let nested = doc["mcp"]["servers"].get("hypr-computer").cloned();
                let flat = doc["mcp"].get("hypr-computer").cloned();
                assert!(
                    nested.is_none() || flat.is_none(),
                    "opencode has hypr-computer twice: {doc:#}"
                );
                nested.or(flat)
            }
            "gemini" => read_json(&self.gemini_config())?["mcpServers"]
                .get("hypr-computer")
                .cloned(),
            "cursor" => read_json(&self.cursor_config())?["mcpServers"]
                .get("hypr-computer")
                .cloned(),
            other => panic!("no client {other}"),
        }
    }

    /// Asserts `client`'s `hypr-computer` entry starts the installed shim
    /// with no arguments, in that client's format.
    #[track_caller]
    pub fn assert_points_at_shim(&self, client: &str) {
        let entry = self
            .entry(client)
            .unwrap_or_else(|| panic!("{client} has no hypr-computer server"));
        let shim = self.shim();
        let no_args = |e: &Value| {
            e.get("args")
                .is_none_or(|a| a.as_array().is_some_and(|a| a.is_empty()))
        };
        let ok = match client {
            "claude" => {
                entry["scope"] == "user" && entry["command"] == shim.as_str() && no_args(&entry)
            }
            "opencode" => entry["type"] == "local" && entry["command"] == serde_json::json!([shim]),
            "cursor" => {
                entry["type"] == "stdio" && entry["command"] == shim.as_str() && no_args(&entry)
            }
            _ => entry["command"] == shim.as_str() && no_args(&entry),
        };
        assert!(
            ok,
            "{client}'s hypr-computer must start {shim} with no arguments; it is {entry:#}"
        );
    }

    /// Every `systemctl` call, each as its words.
    pub fn systemctl_calls(&self) -> Vec<Vec<String>> {
        self.log("systemctl.log")
            .iter()
            .map(|l| l.split_whitespace().map(str::to_owned).collect())
            .collect()
    }

    /// Whether the fake systemd has `unit` enabled.
    pub fn enabled(&self, unit: &str) -> bool {
        self.state().join("systemd/enabled").join(unit).exists()
    }

    /// `$XDG_RUNTIME_DIR/hypr-computer`.
    pub fn runtime_files(&self) -> PathBuf {
        self.env.daemon_dir()
    }
}

pub fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    Some(
        serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{} isn't JSON: {e}\n{text}", path.display())),
    )
}

/// Every entry under `top`, by its path relative to `top`: its kind, mode,
/// and bytes or link target. Paths under any of `skip` (relative) are left out.
pub fn snapshot(top: &Path, skip: &[&str]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    walk(top, top, skip, &mut out);
    out
}

fn walk(top: &Path, dir: &Path, skip: &[&str], out: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let rel = path
            .strip_prefix(top)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if skip
            .iter()
            .any(|s| rel == *s || rel.starts_with(&format!("{s}/")))
        {
            continue;
        }
        let meta = fs::symlink_metadata(&path).unwrap();
        let mode = meta.permissions().mode() & 0o7777;
        let what = if meta.file_type().is_symlink() {
            format!("link -> {}", fs::read_link(&path).unwrap().display())
        } else if meta.is_dir() {
            walk(top, &path, skip, out);
            format!("dir {mode:o}")
        } else {
            let bytes = fs::read(&path).unwrap();
            format!(
                "file {mode:o} {} bytes, sum {}",
                bytes.len(),
                bytes
                    .iter()
                    .fold(0u64, |h, b| h.wrapping_mul(1_099_511_628_211)
                        ^ u64::from(*b))
            )
        };
        out.insert(rel, what);
    }
}

/// Differences between two snapshots, one line each.
pub fn diff(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in before {
        match after.get(k) {
            None => out.push(format!("gone: {k} ({v})")),
            Some(w) if w != v => out.push(format!("changed: {k}: {v} -> {w}")),
            _ => {}
        }
    }
    for (k, v) in after {
        if !before.contains_key(k) {
            out.push(format!("new: {k} ({v})"));
        }
    }
    out
}

/// The inode of `path`, to tell whether a file was replaced.
pub fn inode(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

/// Saved browser profiles, as Chromium leaves them, under `profiles`.
pub fn make_profiles(profiles: &Path) {
    for (name, cookie) in [("work", vec![7u8; 3000]), ("bank", (0..=255u8).collect())] {
        let default = profiles.join(name).join("Default");
        fs::create_dir_all(&default).unwrap();
        fs::write(default.join("Cookies"), cookie).unwrap();
        fs::write(
            default.join("Preferences"),
            format!("{{\"name\":\"{name}\"}}"),
        )
        .unwrap();
        std::os::unix::fs::symlink("myhost-4242", profiles.join(name).join("SingletonLock"))
            .unwrap();
        for f in ["Cookies", "Preferences"] {
            fs::set_permissions(default.join(f), fs::Permissions::from_mode(0o600)).unwrap();
        }
        fs::set_permissions(&default, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(profiles.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::set_permissions(profiles, fs::Permissions::from_mode(0o700)).unwrap();
}
