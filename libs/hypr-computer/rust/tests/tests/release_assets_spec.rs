//! #40: a release carries the binaries. `scripts/release.sh` keeps the
//! versions of plugin.json, rust/Cargo.toml and rust/Cargo.lock's workspace
//! members in step, and, after CI passes on the release commit, attaches one
//! `hypr-computer-linux-<arch>.tar.gz` per arch (the four binaries of that
//! commit's `binaries` run, and its install.sh) to the GitHub release. With
//! missing or wrong artifacts it tags nothing and releases nothing.
//! Interface: tests/install/README.md, "Layer 5".
//!
//! These run in `cargo test`: `gh` is a stub that answers from files and
//! records what it was asked, and the release runs in a throwaway repo with
//! a throwaway origin.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const REPO: &str = "example/hypr-computer";
const BINARIES: [&str; 4] = [
    "hypr-computer",
    "hypr-computer-daemon",
    "hypr-computer-shim",
    "hypr-computer-screen",
];
const ARCHES: [(&str, u8); 2] = [("x86_64", 62), ("aarch64", 183)];

fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// A tiny file that `tests/release/check_artifacts.sh` takes for a 64-bit
/// little-endian ELF executable for `machine`, with `tag` after the header.
fn elf(machine: u8, tag: &str) -> Vec<u8> {
    let mut b = vec![0u8; 64];
    b[..4].copy_from_slice(b"\x7fELF");
    b[4] = 2; // 64-bit
    b[5] = 1; // little-endian
    b[6] = 1;
    b[16] = 2; // ET_EXEC
    b[18] = machine;
    b.extend_from_slice(tag.as_bytes());
    b
}

/// The stub `gh`. `run download` lays out `artifacts/` as the real one does
/// (`-n NAME -D DIR`: NAME's files in DIR; no `-n`: one dir per artifact);
/// `release create|upload` keeps a copy of every file it is given in
/// `uploaded/`; `run list` names run 4242 (the binaries run), which `run watch` passes,
/// except for the rust and ci pre-check, which gets one green run (#184); `workflow run`
/// (dispatching CI) succeeds.
struct Gh {
    dir: tempfile::TempDir,
}

impl Gh {
    fn new() -> Gh {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        for sub in ["bin", "artifacts", "uploaded"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let script = format!(
            r#"#!/usr/bin/env bash
d='{d}'
printf '%s\n' "$*" >> "$d/calls"
case "$1 $2" in
  "repo view") echo '{REPO}'; exit 0 ;;
  "workflow run"|"workflow view"|"workflow enable") exit 0 ;;
  "run list")
    case "$*" in
      *"--workflow rust "*|*"--workflow ci "*) printf 'completed\tsuccess\n' ;;
      *) echo 4242 ;;
    esac
    exit 0 ;;
  "run watch") exit 0 ;;
  "run view") echo success; exit 0 ;;
  "run download")
    shift 2; name="" out=.
    while [ $# -gt 0 ]; do
      case "$1" in
        -n|--name) name=$2; shift ;; --name=*) name=${{1#*=}} ;;
        -D|--dir) out=$2; shift ;; --dir=*) out=${{1#*=}} ;;
      esac; shift
    done
    [ -n "$(ls -A "$d/artifacts")" ] || {{ echo "no artifacts found" >&2; exit 1; }}
    mkdir -p "$out"
    if [ -n "$name" ]; then
      [ -d "$d/artifacts/$name" ] || {{ echo "no artifact $name" >&2; exit 1; }}
      cp -p "$d/artifacts/$name/." "$out/" -r
    else
      cp -pr "$d/artifacts/." "$out/"
    fi
    exit 0 ;;
  "release create"|"release upload")
    for a in "$@"; do f=${{a%%#*}}; [ -f "$f" ] && cp "$f" "$d/uploaded/"; done
    echo "https://github.com/{REPO}/releases/tag/$3"; exit 0 ;;
  "release view") echo "https://github.com/{REPO}/releases/latest"; exit 0 ;;
esac
exit 1
"#,
            d = dir.path().display()
        );
        fs::write(bin.join("gh"), script).unwrap();
        fs::set_permissions(bin.join("gh"), fs::Permissions::from_mode(0o755)).unwrap();
        Gh { dir }
    }

    /// The `binaries` run's artifacts: per arch, the four binaries, mode 0644
    /// as artifacts have them. `wrong_arch` builds aarch64's for x86-64.
    fn artifacts(&self, wrong_arch: bool) {
        for (arch, machine) in ARCHES {
            let dir = self.artifact_dir(arch);
            fs::create_dir_all(&dir).unwrap();
            let machine = if wrong_arch { 62 } else { machine };
            for bin in BINARIES {
                fs::write(dir.join(bin), elf(machine, &format!("{arch}/{bin}"))).unwrap();
                fs::set_permissions(dir.join(bin), fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
    }

    fn artifact_dir(&self, arch: &str) -> PathBuf {
        self.dir
            .path()
            .join("artifacts")
            .join(format!("hypr-computer-linux-{arch}"))
    }

    fn uploaded(&self) -> PathBuf {
        self.dir.path().join("uploaded")
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        let path = format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        cmd.env("PATH", path)
            .env_remove("HC_LIVE_REPO")
            .env_remove("GH_TOKEN")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t");
        cmd
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn copy(from: &Path, to: &Path) {
    if from.is_dir() {
        fs::create_dir_all(to).unwrap();
        for e in fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            copy(&e.path(), &to.join(e.file_name()));
        }
    } else {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(from, to).unwrap();
    }
}

/// `version = "..."` of every workspace member in a Cargo.lock (the
/// packages with no `source`) set to `version`.
fn with_member_versions(lock: &str, version: &str) -> String {
    let mut out = String::new();
    for (i, block) in lock.split("\n[[package]]\n").enumerate() {
        // The first block is the file's header, not a package.
        let piece = if i > 0 && !block.contains("\nsource = ") {
            block
                .lines()
                .map(|l| {
                    if l.starts_with("version = ") {
                        format!("version = \"{version}\"")
                    } else {
                        l.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + if block.ends_with('\n') { "\n" } else { "" }
        } else {
            block.to_owned()
        };
        if i > 0 {
            out.push_str("\n[[package]]\n");
        }
        out.push_str(&piece);
    }
    out
}

fn member_versions(lock: &str) -> Vec<(String, String)> {
    let doc: toml::Table = lock.parse().unwrap();
    doc["package"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p.get("source").is_none())
        .map(|p| {
            (
                p["name"].as_str().unwrap().to_owned(),
                p["version"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn plugin_version(text: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(text).unwrap();
    v["version"].as_str().unwrap().to_owned()
}

fn cargo_version(text: &str) -> String {
    let doc: toml::Table = text.parse().unwrap();
    doc["workspace"]["package"]["version"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A throwaway checkout of main at version 0.8.0 everywhere, with an origin.
struct Release {
    dir: tempfile::TempDir,
    lock_before: String,
}

impl Release {
    fn new() -> Release {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        git(dir.path(), &["init", "-q", "--bare", "origin.git"]);
        git(&work, &["init", "-q", "-b", "main"]);
        for p in [
            "scripts",
            "tests/release",
            ".claude-plugin",
            "install.sh",
            "rust/Cargo.toml",
            "rust/Cargo.lock",
        ] {
            if source().join(p).exists() {
                copy(&source().join(p), &work.join(p));
            }
        }
        let plugin = work.join(".claude-plugin/plugin.json");
        let mut v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&plugin).unwrap()).unwrap();
        v["version"] = "0.8.0".into();
        fs::write(&plugin, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
        let cargo = work.join("rust/Cargo.toml");
        let text = fs::read_to_string(&cargo).unwrap();
        let old = cargo_version(&text);
        let text = text.replacen(
            &format!("[workspace.package]\nversion = \"{old}\""),
            "[workspace.package]\nversion = \"0.8.0\"",
            1,
        );
        assert_eq!(
            cargo_version(&text),
            "0.8.0",
            "couldn't set the version in Cargo.toml"
        );
        fs::write(&cargo, text).unwrap();
        let lock = work.join("rust/Cargo.lock");
        let lock_before = with_member_versions(&fs::read_to_string(&lock).unwrap(), "0.8.0");
        fs::write(&lock, &lock_before).unwrap();
        git(&work, &["add", "-A"]);
        git(
            &work,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "base",
            ],
        );
        let origin = dir.path().join("origin.git");
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "-q", "-u", "origin", "main"]);
        Release { dir, lock_before }
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    /// `scripts/release.sh major`, answering "y" to go on.
    fn run(&self, gh: &Gh) -> Output {
        let mut child = gh
            .command("bash")
            .arg("scripts/release.sh")
            .arg("major")
            .current_dir(self.work())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(b"y\n");
        child.wait_with_output().unwrap()
    }

    fn origin_tags(&self) -> String {
        git(&self.dir.path().join("origin.git"), &["tag", "--list"])
    }

    fn show(&self, rev: &str) -> String {
        git(&self.dir.path().join("origin.git"), &["show", rev])
    }
}

fn said(out: &Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The entries of a tarball: (name without "./", mode, bytes).
fn unpack(tarball: &Path) -> Vec<(String, u32, Vec<u8>)> {
    let to = tempfile::tempdir().unwrap();
    let ok = Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(to.path())
        .status()
        .unwrap()
        .success();
    assert!(ok, "{} isn't a gzipped tarball", tarball.display());
    let mut out = Vec::new();
    for e in fs::read_dir(to.path()).unwrap() {
        let e = e.unwrap();
        let meta = e.metadata().unwrap();
        assert!(
            meta.is_file(),
            "{}: everything sits at the top level, no folder: {:?}",
            tarball.display(),
            e.file_name()
        );
        out.push((
            e.file_name().to_string_lossy().into_owned(),
            meta.permissions().mode() & 0o777,
            fs::read(e.path()).unwrap(),
        ));
    }
    out.sort();
    out
}

#[test]
fn a_release_attaches_both_architectures_binaries_and_the_installer() {
    let release = Release::new();
    let gh = Gh::new();
    gh.artifacts(false);

    let out = release.run(&gh);
    assert!(out.status.success(), "the release failed\n{}", said(&out));
    assert!(
        release.origin_tags().lines().any(|t| t == "v1.0.0"),
        "{}",
        said(&out)
    );
    assert!(
        gh.calls()
            .iter()
            .any(|c| c.starts_with("release create v1.0.0")
                || c.starts_with("release upload v1.0.0")),
        "{:?}",
        gh.calls()
    );

    let installer = release.show("v1.0.0:install.sh");
    for (arch, _) in ARCHES {
        let asset = gh
            .uploaded()
            .join(format!("hypr-computer-linux-{arch}.tar.gz"));
        assert!(
            asset.is_file(),
            "no {} was attached\n{}",
            asset.display(),
            said(&out)
        );
        let entries = unpack(&asset);
        let names: Vec<&str> = entries.iter().map(|(n, _, _)| n.as_str()).collect();
        let mut want: Vec<&str> = BINARIES.iter().copied().chain(["install.sh"]).collect();
        want.sort();
        assert_eq!(names, want, "{}", asset.display());
        for (name, mode, bytes) in &entries {
            if name == "install.sh" {
                assert_eq!(
                    String::from_utf8_lossy(bytes).trim(),
                    installer.trim(),
                    "the installer must be the release commit's"
                );
            } else {
                assert_eq!(*mode, 0o755, "{arch}/{name} has mode {mode:o}");
                assert_eq!(
                    bytes,
                    &fs::read(gh.artifact_dir(arch).join(name)).unwrap(),
                    "{arch}/{name} must be the binaries run's"
                );
            }
        }
    }
}

#[test]
fn a_release_bumps_every_version_together_and_nothing_else_in_the_lock() {
    let release = Release::new();
    let gh = Gh::new();
    gh.artifacts(false);

    let out = release.run(&gh);
    assert!(out.status.success(), "the release failed\n{}", said(&out));

    assert_eq!(
        plugin_version(&release.show("v1.0.0:.claude-plugin/plugin.json")),
        "1.0.0"
    );
    assert_eq!(
        cargo_version(&release.show("v1.0.0:rust/Cargo.toml")),
        "1.0.0"
    );
    let lock = release.show("v1.0.0:rust/Cargo.lock");
    for (name, version) in member_versions(&lock) {
        assert_eq!(version, "1.0.0", "Cargo.lock's {name}");
    }
    assert_eq!(
        lock.trim(),
        with_member_versions(&release.lock_before, "1.0.0").trim(),
        "the release changed more of Cargo.lock than the workspace members' versions"
    );
}

#[test]
fn without_good_binaries_nothing_is_tagged_or_released() {
    for wrong_arch in [None, Some(true)] {
        let release = Release::new();
        let gh = Gh::new();
        if let Some(wrong) = wrong_arch {
            gh.artifacts(wrong);
        }

        let out = release.run(&gh);

        assert!(
            !out.status.success(),
            "the release must fail\n{}",
            said(&out)
        );
        assert!(
            !release.origin_tags().lines().any(|t| t.starts_with('v')),
            "a tag was pushed without good binaries\n{}",
            said(&out)
        );
        assert!(
            !gh.calls()
                .iter()
                .any(|c| c.starts_with("release create") || c.starts_with("release upload")),
            "a release was made without good binaries: {:?}",
            gh.calls()
        );
        let text = said(&out).to_lowercase();
        assert!(
            text.contains("binaries") || text.contains("artifact"),
            "it must say the binaries are why\n{}",
            said(&out)
        );
    }
}

#[test]
fn the_repo_keeps_its_versions_in_step() {
    let plugin =
        plugin_version(&fs::read_to_string(source().join(".claude-plugin/plugin.json")).unwrap());
    let cargo = cargo_version(&fs::read_to_string(source().join("rust/Cargo.toml")).unwrap());
    assert_eq!(
        cargo, plugin,
        "rust/Cargo.toml's version must be the release's (plugin.json), so `hypr-computer version` tells the truth"
    );
    let lock = fs::read_to_string(source().join("rust/Cargo.lock")).unwrap();
    for (name, version) in member_versions(&lock) {
        assert_eq!(version, plugin, "Cargo.lock's {name}");
    }
}
