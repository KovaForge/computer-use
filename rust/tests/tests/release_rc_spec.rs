//! Black-box spec for `scripts/release.sh` release-candidate (`rc`) and `promote` workflows.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BINARIES: [&str; 4] = [
    "hypr-computer",
    "hypr-computer-daemon",
    "hypr-computer-shim",
    "hypr-computer-screen",
];
const ARCHES: [(&str, u8); 2] = [("x86_64", 62), ("aarch64", 183)];
const GREEN: &str = "completed\tsuccess";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn tiny_elf(machine: u8, tag: &str) -> Vec<u8> {
    let mut b = vec![0u8; 64];
    b[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    b[16] = 2;
    b[18] = machine;
    b.extend_from_slice(tag.as_bytes());
    b
}

fn with_git_env(cmd: &mut Command) -> &mut Command {
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
}

fn git_cmd(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    with_git_env(cmd.args(args).current_dir(dir));
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", fmt_output(&out));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn copy_tree(from: &Path, to: &Path) {
    if from.is_dir() {
        fs::create_dir_all(to).unwrap();
        for e in fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            copy_tree(&e.path(), &to.join(e.file_name()));
        }
    } else {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(from, to).unwrap();
    }
}

fn fmt_output(out: &Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

struct ReleaseHarness {
    dir: tempfile::TempDir,
}

impl ReleaseHarness {
    fn new(version: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for sub in [
            "gh/bin",
            "gh/artifacts",
            "gh/runs/rust",
            "gh/runs/ci",
            "work/rust",
            "work/.claude-plugin",
        ] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }

        let gh_root = dir.path().join("gh");
        let stub = format!(
            r#"#!/usr/bin/env bash
d='{d}'
printf '%s\n' "$*" >> "$d/calls"
case "$1 $2" in
  "run list")
    wf=""; sha=""; limit=20; shift 2
    while [ $# -gt 0 ]; do
      case "$1" in --workflow) wf=$2; shift ;; --commit) sha=$2; shift ;; --limit) limit=$2; shift ;; esac
      shift
    done
    [ "$wf" = binaries ] && {{ echo 4242; exit 0; }}
    head -n "$limit" "$d/runs/$wf/$sha" 2>/dev/null || true; exit 0 ;;
  "run watch") exit 0 ;;
  "run download")
    shift 2; out=.
    while [ $# -gt 0 ]; do
      case "$1" in -D|--dir) out=$2; shift ;; --dir=*) out=${{1#*=}} ;; esac
      shift
    done
    mkdir -p "$out" && cp -pr "$d/artifacts/." "$out/"; exit 0 ;;
  "release create"|"release view")
    echo "https://github.com/example/hypr-computer/releases/tag/$3"; exit 0 ;;
esac
exit 1
"#,
            d = gh_root.display()
        );
        let gh_bin = gh_root.join("bin/gh");
        fs::write(&gh_bin, stub).unwrap();
        fs::set_permissions(&gh_bin, fs::Permissions::from_mode(0o755)).unwrap();
        for (arch, machine) in ARCHES {
            let art = gh_root
                .join("artifacts")
                .join(format!("hypr-computer-linux-{arch}"));
            fs::create_dir_all(&art).unwrap();
            for bin in BINARIES {
                fs::write(art.join(bin), tiny_elf(machine, &format!("{arch}/{bin}"))).unwrap();
                fs::set_permissions(art.join(bin), fs::Permissions::from_mode(0o644)).unwrap();
            }
        }

        let work = dir.path().join("work");
        git_cmd(dir.path(), &["init", "-q", "--bare", "origin.git"]);
        git_cmd(&work, &["init", "-q", "-b", "main"]);
        for p in ["scripts", "tests/release", "install.sh"] {
            copy_tree(&repo().join(p), &work.join(p));
        }
        fs::write(
            work.join(".claude-plugin/plugin.json"),
            format!("{{\n  \"name\": \"hypr-computer\",\n  \"version\": \"{version}\"\n}}\n"),
        )
        .unwrap();
        fs::write(
            work.join("rust/Cargo.toml"),
            format!("[workspace.package]\nversion = \"{version}\"\n"),
        )
        .unwrap();
        fs::write(
            work.join("rust/Cargo.lock"),
            format!("[[package]]\nname = \"cli\"\nversion = \"{version}\"\n"),
        )
        .unwrap();
        git_cmd(&work, &["add", "-A"]);
        git_cmd(&work, &["commit", "-qm", "base"]);
        let origin = dir.path().join("origin.git");
        git_cmd(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git_cmd(&work, &["push", "-q", "-u", "origin", "main"]);
        Self { dir }
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn head(&self) -> String {
        git_cmd(&self.work(), &["rev-parse", "HEAD"])
    }

    fn set_head_run(&self, wf: &str, status_line: &str) {
        let sha = self.head();
        fs::write(
            self.dir.path().join("gh/runs").join(wf).join(&sha),
            format!("{status_line}\n"),
        )
        .unwrap();
    }

    fn mark_head_green(&self) {
        for wf in ["rust", "ci"] {
            self.set_head_run(wf, GREEN);
        }
    }

    fn gh_calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("gh/calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn release_create_call(&self, tag: &str) -> String {
        let prefix = format!("release create {tag} ");
        self.gh_calls()
            .into_iter()
            .find(|c| c.starts_with(&prefix))
            .unwrap_or_else(|| panic!("expected `gh {prefix}...` in {:?}", self.gh_calls()))
    }

    fn origin_tags(&self) -> Vec<String> {
        git_cmd(&self.dir.path().join("origin.git"), &["tag", "--list"])
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn show(&self, rev: &str) -> String {
        git_cmd(&self.dir.path().join("origin.git"), &["show", rev])
    }

    fn assert_version_at(&self, tag: &str, version: &str) {
        assert!(self.origin_tags().iter().any(|t| t == tag), "missing {tag}");
        let plugin: serde_json::Value =
            serde_json::from_str(&self.show(&format!("{tag}:.claude-plugin/plugin.json"))).unwrap();
        assert_eq!(plugin["version"], version);
        for file in ["rust/Cargo.toml", "rust/Cargo.lock"] {
            assert!(
                self.show(&format!("{tag}:{file}"))
                    .contains(&format!("version = \"{version}\"")),
                "{tag}:{file} missing {version}"
            );
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.path().join("gh/bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new("bash");
        with_git_env(
            cmd.arg("scripts/release.sh")
                .args(args)
                .current_dir(self.work())
                .env("PATH", path)
                .env_remove("HC_LIVE_REPO")
                .env_remove("GH_TOKEN"),
        );
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(b"y\n");
        child.wait_with_output().unwrap()
    }
}

#[test]
fn release_script_passes_bash_syntax_check() {
    let out = Command::new("bash")
        .arg("-n")
        .arg(repo().join("scripts/release.sh"))
        .output()
        .unwrap();
    assert!(out.status.success(), "bash -n:\n{}", fmt_output(&out));
}

#[test]
fn release_sh_rejects_bad_arguments() {
    let h = ReleaseHarness::new("1.6.0");
    for args in [
        &[][..],
        &["bogus"][..],
        &["rc", "bogus"][..],
        &["rc", ""][..],
        &["rc", "minor", "extra"][..],
        &["patch", "extra"][..],
        &["promote", "extra"][..],
    ] {
        let out = h.run(args);
        assert!(!out.status.success(), "{args:?} must fail");
    }
    assert!(h.origin_tags().is_empty());
}

#[test]
fn release_sh_rc_requires_green_gates_creates_prerelease_and_bumps_rc() {
    // 1. Refused without green rust & ci gates.
    let h = ReleaseHarness::new("1.6.0");
    assert!(!h.run(&["rc"]).status.success());
    assert!(h.origin_tags().is_empty());

    // 2. Stable 1.6.0 + `rc` defaults to minor -> v1.7.0-rc.1 (--prerelease --latest=false).
    h.mark_head_green();
    let rc1 = h.run(&["rc"]);
    assert!(rc1.status.success(), "rc 1:\n{}", fmt_output(&rc1));
    h.assert_version_at("v1.7.0-rc.1", "1.7.0-rc.1");
    let call1 = h.release_create_call("v1.7.0-rc.1");
    assert!(call1.contains("--prerelease") && call1.contains("--latest=false"));
    assert!(!call1.split_whitespace().any(|w| w == "--latest"));

    // 3. On 1.7.0-rc.1 with green HEAD, `rc` bumps -> v1.7.0-rc.2.
    h.mark_head_green();
    let rc2 = h.run(&["rc"]);
    assert!(rc2.status.success(), "rc 2:\n{}", fmt_output(&rc2));
    h.assert_version_at("v1.7.0-rc.2", "1.7.0-rc.2");
    let call2 = h.release_create_call("v1.7.0-rc.2");
    assert!(call2.contains("--prerelease") && call2.contains("--latest=false"));

    // 4. Explicit bump targets: from stable, upgrading RC, and refusing RC downgrades.
    for (start, args, want) in [
        ("1.6.0", &["rc", "patch"][..], Some("v1.6.1-rc.1")),
        ("1.6.0", &["rc", "major"][..], Some("v2.0.0-rc.1")),
        ("1.6.1-rc.1", &["rc", "minor"][..], Some("v1.7.0-rc.1")),
        ("1.7.0-rc.1", &["rc", "major"][..], Some("v2.0.0-rc.1")),
        ("1.7.0-rc.1", &["rc", "patch"][..], None),
        ("2.0.0-rc.1", &["rc", "minor"][..], None),
    ] {
        let h2 = ReleaseHarness::new(start);
        h2.mark_head_green();
        let out = h2.run(args);
        match want {
            Some(tag) => {
                assert!(
                    out.status.success(),
                    "{start} {args:?}:\n{}",
                    fmt_output(&out)
                );
                assert!(h2.origin_tags().iter().any(|t| t == tag));
            }
            None => assert!(!out.status.success(), "{start} {args:?} must fail"),
        }
    }
}

#[test]
fn release_sh_promote_transitions_rc_to_stable_reuses_rc_ci_and_ignores_edge_tag() {
    // 1. Promoting a stable version fails cleanly.
    let stable = ReleaseHarness::new("1.6.0");
    stable.mark_head_green();
    assert!(!stable.run(&["promote"]).status.success());

    // 2. Cut v1.7.0-rc.1 on green base A, place rolling `edge` tag on HEAD (version-bump-only
    // commit B), then promote directly without re-running rust/ci.
    let h = ReleaseHarness::new("1.6.0");
    git_cmd(&h.work(), &["tag", "-a", "v1.6.0", "-m", "v1.6.0"]);
    git_cmd(&h.work(), &["push", "-q", "origin", "v1.6.0"]);
    h.mark_head_green();
    let rc1 = h.run(&["rc"]);
    assert!(rc1.status.success(), "rc 1:\n{}", fmt_output(&rc1));

    git_cmd(&h.work(), &["tag", "-f", "edge", "HEAD"]);
    git_cmd(&h.work(), &["push", "-qf", "origin", "refs/tags/edge"]);
    git_cmd(&h.work(), &["tag", "edge-42-abcdef1", "HEAD"]);
    git_cmd(&h.work(), &["push", "-q", "origin", "edge-42-abcdef1"]);

    let prom = h.run(&["promote"]);
    assert!(prom.status.success(), "promote:\n{}", fmt_output(&prom));
    h.assert_version_at("v1.7.0", "1.7.0");

    let call = h.release_create_call("v1.7.0");
    assert!(call.split_whitespace().any(|w| w == "--latest"));
    assert!(!call.contains("--prerelease"));
    assert!(!call.contains("--notes-start-tag edge"));
    assert!(call.contains("--notes-start-tag v1.6.0"));

    // 3. Promoting after a non-version code change without green gates is refused.
    let h_code = ReleaseHarness::new("1.6.0");
    h_code.mark_head_green();
    assert!(h_code.run(&["rc"]).status.success());
    fs::write(h_code.work().join("notes.txt"), "new code\n").unwrap();
    git_cmd(&h_code.work(), &["add", "notes.txt"]);
    git_cmd(&h_code.work(), &["commit", "-qm", "code change after rc"]);
    git_cmd(&h_code.work(), &["push", "-q", "origin", "main"]);
    assert!(!h_code.run(&["promote"]).status.success());

    // 4. Matching bump kind promotes to stable; mismatched bump kind is refused.
    for (start, kind, want) in [
        ("1.6.1-rc.1", "patch", Some("v1.6.1")),
        ("1.7.0-rc.2", "minor", Some("v1.7.0")),
        ("2.0.0-rc.1", "major", Some("v2.0.0")),
        ("1.7.0-rc.2", "patch", None),
    ] {
        let h3 = ReleaseHarness::new(start);
        h3.mark_head_green();
        let out = h3.run(&[kind]);
        match want {
            Some(tag) => {
                assert!(
                    out.status.success(),
                    "{kind} on {start}:\n{}",
                    fmt_output(&out)
                );
                assert!(h3.origin_tags().iter().any(|t| t == tag));
            }
            None => assert!(!out.status.success(), "{kind} on {start} must fail"),
        }
    }
}

#[test]
fn release_sh_promote_handles_moved_edge_tag_and_strict_ci_gates() {
    // 1. Origin force-pushes rolling `edge` ahead of local `edge` tag before promote:
    //    `git fetch --tags --force` must update local `edge` instead of aborting.
    let h_edge = ReleaseHarness::new("1.6.0");
    git_cmd(&h_edge.work(), &["tag", "-a", "v1.6.0", "-m", "v1.6.0"]);
    git_cmd(&h_edge.work(), &["tag", "-f", "edge", "HEAD"]);
    git_cmd(&h_edge.work(), &["push", "-q", "origin", "v1.6.0", "edge"]);
    h_edge.mark_head_green();
    let rc1 = h_edge.run(&["rc"]);
    assert!(rc1.status.success(), "rc 1:\n{}", fmt_output(&rc1));
    let rc_sha = h_edge.head();
    // Move `edge` on origin only, leaving local `refs/tags/edge` on the older base commit.
    git_cmd(
        &h_edge.dir.path().join("origin.git"),
        &["tag", "-f", "edge", &rc_sha],
    );
    let prom = h_edge.run(&["promote"]);
    assert!(
        prom.status.success(),
        "promote with moved origin edge tag:\n{}",
        fmt_output(&prom)
    );
    h_edge.assert_version_at("v1.7.0", "1.7.0");

    // 2. A non-version edit inside an allowed file (Cargo.toml) after `rc` without green CI
    //    must NOT be treated as a version-bump-only commit.
    let h_toml = ReleaseHarness::new("1.6.0");
    h_toml.mark_head_green();
    assert!(h_toml.run(&["rc"]).status.success());
    let toml_path = h_toml.work().join("rust/Cargo.toml");
    let mut toml_body = fs::read_to_string(&toml_path).unwrap();
    toml_body.push_str("rust-version = \"1.85\"\n");
    fs::write(&toml_path, toml_body).unwrap();
    git_cmd(&h_toml.work(), &["add", "rust/Cargo.toml"]);
    git_cmd(
        &h_toml.work(),
        &["commit", "-qm", "change rust-version in Cargo.toml"],
    );
    git_cmd(&h_toml.work(), &["push", "-q", "origin", "main"]);
    assert!(
        !h_toml.run(&["promote"]).status.success(),
        "promote must refuse non-version changes in Cargo.toml without green CI"
    );

    // 3. An explicit failed or in-progress workflow run on the version-bump-only HEAD must
    //    NOT be overridden by falling back to the parent commit's green run.
    let h_gate = ReleaseHarness::new("1.6.0");
    h_gate.mark_head_green();
    assert!(h_gate.run(&["rc"]).status.success());

    h_gate.set_head_run("rust", "completed\tfailure");
    assert!(
        !h_gate.run(&["promote"]).status.success(),
        "promote must not override failed rust run on HEAD"
    );

    h_gate.set_head_run("rust", "in_progress\tnull");
    assert!(
        !h_gate.run(&["promote"]).status.success(),
        "promote must not override in-progress rust run on HEAD"
    );

    // Once HEAD's rust run is green (while ci has no run on HEAD and inherits parent's green run),
    // promote succeeds.
    h_gate.set_head_run("rust", GREEN);
    let prom_ok = h_gate.run(&["promote"]);
    assert!(
        prom_ok.status.success(),
        "promote with green HEAD rust + inherited parent ci:\n{}",
        fmt_output(&prom_ok)
    );
    h_gate.assert_version_at("v1.7.0", "1.7.0");
}
