//! #184 (3): a release reuses a green CI run instead of re-running it.
//!
//! `scripts/release.sh`, before it asks "Continue?" or changes anything,
//! requires that the commit being released (HEAD = origin/main) has a
//! successful latest run of workflow `rust` and of workflow `ci`. Otherwise
//! it exits non-zero, names each workflow that is missing, still running or
//! failed, tells the user to start it with `gh workflow run <wf> --ref main`,
//! and does nothing else (no commit, push, tag, release). After the version
//! bump it neither dispatches nor waits for `rust`/`ci`: it waits only for
//! the bump commit's `binaries` run, then continues as before (download,
//! check, pack, tag).
//!
//! The interface the stub `gh` supports (what the script may call):
//! - `gh run list --workflow rust|ci --commit <sha> [--limit N] [--json ..]
//!   [--jq ..]`: both `--workflow` and `--commit` are required. The stub
//!   prints, for that workflow and commit, the file's lines newest run
//!   first, at most N (default 20), ignoring `--json`/`--jq`: the script's
//!   `--jq` is expected to yield one line per run, `<status>\t<conclusion>`
//!   (e.g. `completed\tsuccess`, `in_progress\t`), so the script must read
//!   only the FIRST line (the latest run); no line means no run. Exit 0.
//! - `gh run list --workflow binaries ...`: prints `4242` for any commit.
//! - `gh run watch 4242 ...`: exits 0, or 1 when the test made it fail.
//! - `gh run download ...`: exits 1 (the tests stop the release there).
//! - `gh workflow run ...`, `gh release ...`: recorded and exit 0, so a
//!   script that wrongly calls them is caught by the recorded calls.
//!
//! Every call is recorded in `calls`, one per line.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BINARIES_RUN: &str = "4242";

fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

const STUB: &str = r#"#!/usr/bin/env bash
d='@D@'
printf '%s\n' "$*" >> "$d/calls"
case "$1 $2" in
  "run list")
    wf=""; sha=""; limit=20; shift 2
    while [ $# -gt 0 ]; do
      case "$1" in
        --workflow) wf=$2; shift ;;
        --commit) sha=$2; shift ;;
        --limit) limit=$2; shift ;;
      esac
      shift
    done
    [ -n "$wf" ] && [ -n "$sha" ] || { echo "run list needs --workflow and --commit" >&2; exit 1; }
    if [ "$wf" = binaries ]; then echo @RUN@; exit 0; fi
    head -n "$limit" "$d/runs/$wf/$sha" 2>/dev/null
    exit 0 ;;
  "run watch") [ -e "$d/watch_fails" ] && exit 1; exit 0 ;;
  "run download") exit 1 ;;
  "workflow run"|"release create"|"release view") exit 0 ;;
esac
exit 1
"#;

struct Gh {
    dir: tempfile::TempDir,
}

impl Gh {
    fn new() -> Gh {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = STUB
            .replace("@D@", &dir.path().display().to_string())
            .replace("@RUN@", BINARIES_RUN);
        fs::write(bin.join("gh"), script).unwrap();
        fs::set_permissions(bin.join("gh"), fs::Permissions::from_mode(0o755)).unwrap();
        Gh { dir }
    }

    /// Workflow `wf`'s runs on `sha`, newest first, as `<status>\t<conclusion>`.
    fn runs(&self, wf: &str, sha: &str, runs: &[&str]) {
        let dir = self.dir.path().join("runs").join(wf);
        fs::create_dir_all(&dir).unwrap();
        let lines: String = runs.iter().map(|r| format!("{r}\n")).collect();
        fs::write(dir.join(sha), lines).unwrap();
    }

    fn watch_fails(&self) {
        fs::write(self.dir.path().join("watch_fails"), "").unwrap();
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
            .env_remove("GH_TOKEN");
        cmd
    }
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", said(&out));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// A throwaway copy of the release script and what it uses (including a
/// minimal `rust/Cargo.toml` and `Cargo.lock` for the version bump), as
/// `main` of a repo whose origin is a throwaway bare repo.
struct Release {
    dir: tempfile::TempDir,
    head: String,
}

impl Release {
    fn new() -> Release {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin.git");
        let work = dir.path().join("work");
        fs::create_dir_all(work.join("rust")).unwrap();
        git(dir.path(), &["init", "-q", "--bare", "origin.git"]);
        git(&work, &["init", "-q", "-b", "main"]);
        for d in ["scripts", ".claude-plugin"] {
            copy_dir(&source().join(d), &work.join(d));
        }
        fs::write(
            work.join("rust/Cargo.toml"),
            "[workspace.package]\nversion = \"0.0.1\"\n",
        )
        .unwrap();
        fs::write(
            work.join("rust/Cargo.lock"),
            "[[package]]\nname = \"a\"\nversion = \"0.0.1\"\n",
        )
        .unwrap();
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
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&work, &["push", "-q", "-u", "origin", "main"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        Release { dir, head }
    }

    fn run(&self, gh: &Gh, answer: &str) -> Output {
        let mut child = gh
            .command("bash")
            .arg("scripts/release.sh")
            .arg("patch")
            .current_dir(self.dir.path().join("work"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(answer.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn origin(&self) -> String {
        git(&self.dir.path().join("origin.git"), &["show-ref"])
    }

    fn origin_main(&self) -> String {
        git(
            &self.dir.path().join("origin.git"),
            &["rev-parse", "refs/heads/main"],
        )
    }
}

const GREEN: &str = "completed\tsuccess";

#[test]
fn a_release_is_refused_unless_rust_and_ci_are_green_on_the_commit() {
    // (rust runs, ci runs, workflows that must be named, workflows that must not).
    type Case = (Vec<&'static str>, Vec<&'static str>, Vec<&'static str>);
    let cases: Vec<Case> = vec![
        (vec![], vec![GREEN], vec!["rust"]),
        (vec![GREEN], vec![], vec!["ci"]),
        (vec![], vec![], vec!["rust", "ci"]),
        (vec!["in_progress\t"], vec![GREEN], vec!["rust"]),
        (vec![GREEN], vec!["queued\t"], vec!["ci"]),
        (vec!["completed\tfailure"], vec![GREEN], vec!["rust"]),
        (vec![GREEN], vec!["completed\tcancelled"], vec!["ci"]),
        (
            vec!["completed\tfailure"],
            vec!["completed\tfailure"],
            vec!["rust", "ci"],
        ),
        // The latest run counts, not an older green one.
        (vec!["completed\tfailure", GREEN], vec![GREEN], vec!["rust"]),
        (vec![GREEN], vec!["in_progress\t", GREEN], vec!["ci"]),
    ];
    for (rust, ci, bad) in cases {
        let release = Release::new();
        let gh = Gh::new();
        gh.runs("rust", &release.head, &rust);
        gh.runs("ci", &release.head, &ci);
        let before = release.origin();
        // "y", so a script that asks first would go on and push.
        let out = release.run(&gh, "y\n");
        let text = said(&out);
        let case = format!("rust={rust:?} ci={ci:?}");
        assert!(!out.status.success(), "{case}: must be refused: {text}");
        assert!(
            !text.contains("Continue?"),
            "{case}: refused before it asks: {text}"
        );
        for wf in ["rust", "ci"] {
            let hint = format!("gh workflow run {wf} --ref main");
            assert_eq!(
                text.contains(&hint),
                bad.contains(&wf),
                "{case}: it must say `{hint}` exactly for a workflow that isn't green: {text}"
            );
        }
        assert_eq!(release.origin(), before, "{case}: a refused release pushed");
        assert_eq!(
            git(&release.dir.path().join("work"), &["rev-parse", "HEAD"]),
            release.head,
            "{case}: a refused release committed"
        );
        let calls = gh.calls();
        for wf in ["rust", "ci"] {
            assert!(
                calls.iter().any(|c| c.starts_with("run list")
                    && c.contains(&format!("--workflow {wf}"))
                    && c.contains(&format!("--commit {}", release.head))),
                "{case}: it must ask for {wf}'s runs on the released commit: {calls:?}"
            );
        }
        assert!(
            !calls.iter().any(|c| c.starts_with("workflow run")
                || c.starts_with("release")
                || c.starts_with("run watch")
                || c.starts_with("run download")),
            "{case}: a refused release did something: {calls:?}"
        );
    }
}

#[test]
fn a_green_run_of_another_commit_does_not_count() {
    let release = Release::new();
    let gh = Gh::new();
    let other = "ffffffffffffffffffffffffffffffffffffffff";
    gh.runs("rust", other, &[GREEN]);
    gh.runs("ci", other, &[GREEN]);
    let out = release.run(&gh, "y\n");
    let text = said(&out);
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("gh workflow run rust --ref main")
            && text.contains("gh workflow run ci --ref main"),
        "{text}"
    );
}

#[test]
fn a_release_with_green_rust_and_ci_goes_on_to_ask() {
    let release = Release::new();
    let gh = Gh::new();
    gh.runs("rust", &release.head, &[GREEN, "completed\tfailure"]);
    gh.runs("ci", &release.head, &[GREEN]);
    let before = release.origin();
    let out = release.run(&gh, "n\n");
    let text = said(&out);
    assert!(
        text.contains("Continue?") && text.contains("aborted"),
        "with rust and ci green it must go on to ask: {text}"
    );
    assert_eq!(release.origin(), before);
}

/// Runs a release of a fully green commit, answering "y", with `binaries`
/// watched fine or failing; returns the output, the bump commit and the calls.
fn release_after_bump(watch_fails: bool) -> (Release, Gh, Output, String) {
    let release = Release::new();
    let gh = Gh::new();
    gh.runs("rust", &release.head, &[GREEN]);
    gh.runs("ci", &release.head, &[GREEN]);
    if watch_fails {
        gh.watch_fails();
    }
    let before = release.origin();
    let out = release.run(&gh, "y\n");
    let bump = release.origin_main();
    assert_ne!(
        release.origin(),
        before,
        "the bump must be pushed: {}",
        said(&out)
    );
    assert_ne!(bump, release.head, "{}", said(&out));
    (release, gh, out, bump)
}

#[test]
fn after_the_bump_only_the_binaries_run_is_waited_for() {
    let (release, gh, out, bump) = release_after_bump(true);
    let text = said(&out);
    assert!(!out.status.success(), "a failed binaries run: {text}");
    assert!(text.contains("binaries"), "{text}");
    let calls = gh.calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("workflow run")),
        "the release must not dispatch rust or ci again: {calls:?}"
    );
    for c in calls.iter().filter(|c| c.starts_with("run list")) {
        if c.contains("--workflow rust") || c.contains("--workflow ci") {
            assert!(
                !c.contains(&bump) && c.contains(&release.head),
                "rust and ci are looked up only on the released commit, never the bump: {c}"
            );
        }
    }
    assert!(
        calls.iter().any(|c| c.starts_with("run list")
            && c.contains("--workflow binaries")
            && c.contains(&format!("--commit {bump}"))),
        "it must look up the bump commit's binaries run: {calls:?}"
    );
    let watches: Vec<_> = calls
        .iter()
        .filter(|c| c.starts_with("run watch"))
        .collect();
    assert_eq!(watches.len(), 1, "it waits for exactly one run: {calls:?}");
    assert!(watches[0].contains(BINARIES_RUN), "{watches:?}");
    assert!(
        !release.origin().contains("refs/tags/"),
        "nothing is tagged after a failed binaries run: {}",
        release.origin()
    );
}

#[test]
fn after_a_green_binaries_run_the_release_goes_on_to_the_artifacts() {
    let (release, gh, out, _) = release_after_bump(false);
    let calls = gh.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("run download") && c.contains(BINARIES_RUN)),
        "after binaries is green it must download that run's artifacts: {calls:?}"
    );
    assert!(!out.status.success(), "the stub's download fails");
    assert!(
        !calls.iter().any(|c| c.starts_with("workflow run")),
        "{calls:?}"
    );
    assert!(!release.origin().contains("refs/tags/"));
}
