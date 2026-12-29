//! User-facing release channels (`stable`, `rc`, `edge`):
//! - Pure `domain::channel` types (`Channel`, `BadChannel`, `format_version`) and `domain::paths`.
//! - `install.sh` end-to-end against a local HTTP releases server (`stable`, `rc`/`--pre` SemVer
//!   ordering `1.2.0-rc.2 < 1.2.0-rc.10 < 1.2.0 < 1.2.1-rc.1`, `edge` + `build-version`, persisted
//!   channel across `--update`, clearing `build-version` when switching `edge -> stable`, uninstall
//!   cleanup, flag validation, and transactional rollback on failed update).
//! - `hypr-computer update` channel validation/forwarding, `hypr-computer version` formatting for
//!   `stable`, `rc`, and `edge` builds, and `hypr-computer --help` documentation.
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

#[path = "../spec40/mod.rs"]
mod spec40;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use domain::channel::{Channel, format_version};
use domain::paths;
use spec40::install::{INSTALL_TIMEOUT, asset_name};
use spec40::{BINARIES, Lab, Ran, repo, workspace_version};

// ---------------------------------------------------------------------------
// 1. Pure domain: Channel, paths, format_version
// ---------------------------------------------------------------------------

#[test]
fn channel_default_parse_display_and_saved() {
    assert_eq!(Channel::default(), Channel::Stable);
    assert_eq!(Channel::ALL, [Channel::Stable, Channel::Rc, Channel::Edge]);

    for (raw, expected) in [
        ("stable", Channel::Stable),
        ("rc", Channel::Rc),
        ("edge", Channel::Edge),
    ] {
        assert_eq!(Channel::parse(raw), Ok(expected));
        assert_eq!(raw.parse::<Channel>(), Ok(expected));
        assert_eq!(expected.as_str(), raw);
        assert_eq!(expected.to_string(), raw);
    }

    for bad in ["", "nightly", "beta", "STABLE", "RC", "Edge", " rc", "rc "] {
        let err = Channel::parse(bad).unwrap_err();
        assert!(
            err.to_string().contains("stable")
                && err.to_string().contains("rc")
                && err.to_string().contains("edge"),
            "error for `{bad}` should name valid channels: {err}"
        );
    }

    assert_eq!(Channel::parse_saved("stable\n"), Some(Channel::Stable));
    assert_eq!(Channel::parse_saved("  rc \n"), Some(Channel::Rc));
    assert_eq!(Channel::parse_saved("edge"), Some(Channel::Edge));
    assert_eq!(Channel::parse_saved(""), None);
    assert_eq!(Channel::parse_saved("   \n"), None);
    assert_eq!(Channel::parse_saved("nightly\n"), None);
}

#[test]
fn paths_channel_and_build_version_files() {
    assert_eq!(
        paths::channel_file(Some(OsStr::new("/tmp/cfg")), Some(OsStr::new("/home/u"))),
        Some(PathBuf::from("/tmp/cfg/hypr-computer/channel"))
    );
    assert_eq!(
        paths::channel_file(None, Some(OsStr::new("/home/u"))),
        Some(PathBuf::from("/home/u/.config/hypr-computer/channel"))
    );
    assert_eq!(
        paths::channel_file(
            Some(OsStr::new("relative/cfg")),
            Some(OsStr::new("/home/u"))
        ),
        Some(PathBuf::from("/home/u/.config/hypr-computer/channel"))
    );
    assert_eq!(paths::channel_file(None, None), None);
    assert_eq!(
        paths::build_version_file(Path::new("/home/u/.local/lib/hypr-computer")),
        PathBuf::from("/home/u/.local/lib/hypr-computer/build-version")
    );
}

#[test]
fn format_version_covers_stable_rc_and_edge() {
    assert_eq!(format_version("1.6.0", None, None), "1.6.0");
    assert_eq!(
        format_version("1.6.0", None, Some(Channel::Stable)),
        "1.6.0"
    );
    assert_eq!(
        format_version("1.6.0", Some("  \n"), Some(Channel::Stable)),
        "1.6.0"
    );
    assert_eq!(
        format_version("1.6.0", Some("1.6.0-edge.e59af91\n"), Some(Channel::Edge)),
        "1.6.0-edge.e59af91 (edge)"
    );
    assert_eq!(
        format_version("1.6.0", Some("1.6.0-edge.e59af91"), None),
        "1.6.0-edge.e59af91 (edge)"
    );
    assert_eq!(
        format_version("1.7.0-rc.1", None, Some(Channel::Rc)),
        "1.7.0-rc.1 (rc)"
    );
    assert_eq!(format_version("1.7.0-rc.1", None, None), "1.7.0-rc.1 (rc)");
    assert_eq!(
        format_version("1.6.0", None, Some(Channel::Rc)),
        "1.6.0 (rc)"
    );
}

// ---------------------------------------------------------------------------
// 2. Local fake HTTP releases server + install.sh end-to-end tests
// ---------------------------------------------------------------------------

struct FakeReleasesServer {
    addr: SocketAddr,
    api_json: Arc<Mutex<String>>,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeReleasesServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let api_json = Arc::new(Mutex::new("[]".to_owned()));
        let files = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let api_clone = Arc::clone(&api_json);
        let files_clone = Arc::clone(&files);
        let reqs_clone = Arc::clone(&requests);
        let stop_clone = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_clone.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = incoming else {
                    continue;
                };
                serve_one(stream, &api_clone, &files_clone, &reqs_clone);
            }
        });

        Self {
            addr,
            api_json,
            files,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn releases_url(&self) -> String {
        format!("http://{}/releases", self.addr)
    }

    fn api_url(&self) -> String {
        format!("http://{}/api/releases?per_page=30", self.addr)
    }

    fn set_api_json(&self, json: serde_json::Value) {
        *self.api_json.lock().unwrap() = json.to_string();
    }

    fn set_file(&self, path: String, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(path, bytes);
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }

    /// Packs a release tarball (4 binaries + `install.sh` + optional `build-version`),
    /// serves it under `/releases/download/<tag>/<asset>`, and optionally under
    /// `/releases/latest/download/<asset>`. Returns the staged directory.
    fn publish(
        &self,
        lab: &Lab,
        tag: &str,
        broken: &[&str],
        marker: &str,
        build_version: Option<&str>,
        latest: bool,
    ) -> PathBuf {
        let stage_name = format!("http-stage-{tag}-{marker}");
        let stage = lab.binaries(&stage_name, &[], broken);
        for bin in BINARIES {
            if broken.contains(&bin) {
                continue;
            }
            let p = stage.join(bin);
            let mut bytes = fs::read(&p).unwrap();
            bytes.extend_from_slice(format!("\nrelease {tag} {marker}\n").as_bytes());
            fs::write(&p, bytes).unwrap();
        }
        fs::copy(repo().join("install.sh"), stage.join("install.sh")).unwrap();
        let mut tar_args: Vec<&str> = BINARIES.to_vec();
        tar_args.push("install.sh");
        if let Some(bv) = build_version {
            fs::write(stage.join("build-version"), format!("{bv}\n")).unwrap();
            tar_args.push("build-version");
        }
        let tarball = lab.env.path(&format!("tar-{tag}-{marker}.tar.gz"));
        let status = Command::new("tar")
            .arg("-C")
            .arg(&stage)
            .arg("-czf")
            .arg(&tarball)
            .args(&tar_args)
            .status()
            .unwrap();
        assert!(status.success(), "tar failed for {tag}");
        let bytes = fs::read(&tarball).unwrap();
        let asset = asset_name();
        self.set_file(format!("/releases/download/{tag}/{asset}"), bytes.clone());
        if latest {
            self.set_file(format!("/releases/latest/download/{asset}"), bytes);
        }
        stage
    }
}

impl Drop for FakeReleasesServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_one(
    mut stream: TcpStream,
    api_json: &Arc<Mutex<String>>,
    files: &Arc<Mutex<HashMap<String, Vec<u8>>>>,
    requests: &Arc<Mutex<Vec<String>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.is_empty() {
        return;
    }
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line == "\r\n" || line == "\n" => break,
            Ok(_) => {}
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if target.is_empty() {
        return;
    }
    requests.lock().unwrap().push(target.to_owned());
    let path = target.split('?').next().unwrap_or(target);

    if path == "/api/releases" {
        let body = api_json.lock().unwrap().clone();
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        if method != "HEAD" {
            let _ = stream.write_all(body.as_bytes());
        }
        let _ = stream.flush();
        return;
    }

    if let Some(body) = files.lock().unwrap().get(path).cloned() {
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        if method != "HEAD" {
            let _ = stream.write_all(&body);
        }
        let _ = stream.flush();
        return;
    }

    let _ = stream
        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.flush();
}

fn run_install_http(
    lab: &Lab,
    server: &FakeReleasesServer,
    script: &Path,
    xdg_config: &Path,
    args: &[&str],
) -> Ran {
    let mut cmd = lab.installer_command(Path::new("bash"));
    cmd.env("HYPR_COMPUTER_RELEASES", server.releases_url())
        .env("HYPR_COMPUTER_RELEASES_API", server.api_url())
        .env("XDG_CONFIG_HOME", xdg_config)
        .arg(script)
        .args(args);
    lab.run(cmd, INSTALL_TIMEOUT)
}

fn run_version_cmd(lab: &Lab, program: &Path, xdg_config: &Path) -> Ran {
    let mut cmd = lab.command(program);
    cmd.env("XDG_CONFIG_HOME", xdg_config).arg("version");
    lab.run(cmd, Duration::from_secs(10))
}

#[test]
fn install_sh_passes_bash_syntax_check() {
    let out = Command::new("bash")
        .arg("-n")
        .arg(repo().join("install.sh"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bash -n install.sh failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn install_sh_stable_channel_ignores_prereleases_and_edge() {
    let lab = Lab::for_installer();
    let server = FakeReleasesServer::start();
    let xdg_config = lab.home().join(".config");

    let stable = server.publish(&lab, "v1.6.0", &[], "stable160", None, true);
    server.publish(&lab, "v1.7.0-rc.10", &[], "rc170", None, false);
    server.publish(
        &lab,
        "edge",
        &[],
        "edge0",
        Some("1.6.0-edge.e59af91"),
        false,
    );
    server.publish(
        &lab,
        "edge-100-abcdef1",
        &[],
        "edge100",
        Some("1.6.0-edge.abcdef1"),
        false,
    );
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-100-abcdef1", "draft": false, "prerelease": true},
        {"tag_name": "edge", "draft": false, "prerelease": true},
        {"tag_name": "v1.7.0-rc.10", "draft": false, "prerelease": true},
        {"tag_name": "v1.6.0", "draft": false, "prerelease": false}
    ]));

    let ran = run_install_http(
        &lab,
        &server,
        &repo().join("install.sh"),
        &xdg_config,
        &["--yes", "--no-system", "--clients=none"],
    );
    ran.assert_ok("default stable install");

    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(stable.join("hypr-computer-daemon")).unwrap(),
        "default install must pick stable latest, ignoring rc and edge"
    );
    assert!(
        !server.requests().iter().any(|r| r.starts_with("/api/")),
        "stable install must not query releases API: {:?}",
        server.requests()
    );
    assert!(
        !xdg_config.join("hypr-computer/channel").exists(),
        "default install without --channel must not create channel file"
    );
    assert!(!lab.lib().join("build-version").exists());
    assert_eq!(lab.forbidden_calls(), Vec::<String>::new());

    let ver = run_version_cmd(
        &lab,
        &lab.home().join(".local/bin/hypr-computer"),
        &xdg_config,
    );
    ver.assert_ok("hypr-computer version on stable");
    assert_eq!(ver.stdout.trim(), workspace_version());
}

#[test]
fn install_sh_rc_and_pre_pick_highest_semver_across_rc_and_stable() {
    let lab = Lab::for_installer();
    let server = FakeReleasesServer::start();
    let xdg_config = lab.env.path("xdg-config");

    server.publish(&lab, "v1.1.0", &[], "s110", None, true);
    server.publish(&lab, "v1.2.0-rc.2", &[], "rc2", None, false);
    let rc10 = server.publish(&lab, "v1.2.0-rc.10", &[], "rc10", None, false);
    server.publish(&lab, "v9.9.9-rc.1", &[], "draft999", None, false);
    server.publish(&lab, "v1.3.0-edge.abc1234", &[], "edgepre", None, false);
    server.publish(
        &lab,
        "edge",
        &[],
        "edge1",
        Some("1.6.0-edge.1111111"),
        false,
    );

    // Out-of-order releases including a draft, edge, -edge prerelease, nested assets,
    // and tricky escaped JSON text inside release notes.
    server.set_api_json(serde_json::json!([
        {
            "tag_name": "v9.9.9-rc.1",
            "draft": true,
            "prerelease": true,
            "body": "draft release"
        },
        {
            "tag_name": "edge",
            "draft": false,
            "prerelease": true,
            "body": "legacy bare edge"
        },
        {
            "tag_name": "edge-100-abcdef1",
            "draft": false,
            "prerelease": true,
            "body": "immutable edge build must be ignored on rc"
        },
        {
            "tag_name": "v1.3.0-edge.abc1234",
            "draft": false,
            "prerelease": true,
            "body": "edge prerelease tag must be ignored on rc"
        },
        {
            "tag_name": "v1.8.0-alpha.1",
            "draft": false,
            "prerelease": true,
            "body": "non-rc prerelease must be ignored on rc"
        },
        {
            "tag_name": "v1.8.0-edge1",
            "draft": false,
            "prerelease": true,
            "body": "edge1 prerelease must be ignored on rc"
        },
        {
            "tag_name": "v1.2.0-rc.2",
            "draft": false,
            "prerelease": true,
            "body": "mentions \"tag_name\": \"v8.8.8\" and \"draft\": true in notes",
            "assets": [{"name": "asset.tar.gz", "uploader": {"login": "bot"}}]
        },
        {
            "tag_name": "v1.2.0-rc.10",
            "draft": false,
            "prerelease": true,
            "body": "tenth candidate"
        },
        {
            "tag_name": "v1.1.0",
            "draft": false,
            "prerelease": false,
            "body": "stable"
        }
    ]));

    // 1. Fresh install with --pre (alias for --channel=rc): 1.2.0-rc.2 < 1.2.0-rc.10.
    let ran = run_install_http(
        &lab,
        &server,
        &repo().join("install.sh"),
        &xdg_config,
        &["--yes", "--no-system", "--clients=none", "--pre"],
    );
    ran.assert_ok("install --pre");

    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(rc10.join("hypr-computer-daemon")).unwrap(),
        "--pre must pick v1.2.0-rc.10 over v1.2.0-rc.2, v1.1.0, draft v9.9.9-rc.1, and edge"
    );
    assert_eq!(
        fs::read_to_string(xdg_config.join("hypr-computer/channel"))
            .unwrap()
            .trim(),
        "rc"
    );
    assert_eq!(lab.forbidden_calls(), Vec::<String>::new());

    // 2. Stable v1.2.0 ships: plain --update reads persisted `rc` channel and picks
    // v1.2.0 > v1.2.0-rc.10.
    let stable120 = server.publish(&lab, "v1.2.0", &[], "s120", None, true);
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-101-fedcba9", "draft": false, "prerelease": true},
        {"tag_name": "edge", "draft": false, "prerelease": true},
        {"tag_name": "v1.2.0-rc.10", "draft": false, "prerelease": true},
        {"tag_name": "v1.2.0", "draft": false, "prerelease": false},
        {"tag_name": "v1.2.0-rc.2", "draft": false, "prerelease": true}
    ]));
    server.clear_requests();

    let upd1 = run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--update"],
    );
    upd1.assert_ok("update on persisted rc channel to v1.2.0");
    assert!(
        server.requests().iter().any(|r| r.starts_with("/api/")),
        "persisted rc update must query releases API: {:?}",
        server.requests()
    );
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(stable120.join("hypr-computer-daemon")).unwrap(),
        "rc channel must prefer stable v1.2.0 over v1.2.0-rc.10"
    );
    assert_eq!(
        fs::read_to_string(xdg_config.join("hypr-computer/channel"))
            .unwrap()
            .trim(),
        "rc"
    );

    // 3. Next, v1.2.1-rc.1 is published: explicit --channel=rc picks v1.2.1-rc.1 > v1.2.0.
    let rc121 = server.publish(&lab, "v1.2.1-rc.1", &[], "rc121", None, false);
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-102-1234567", "draft": false, "prerelease": true},
        {"tag_name": "edge", "draft": false, "prerelease": true},
        {"tag_name": "v1.2.1-rc.1", "draft": false, "prerelease": true},
        {"tag_name": "v1.2.0", "draft": false, "prerelease": false}
    ]));
    let upd2 = run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--update", "--channel=rc"],
    );
    upd2.assert_ok("update with --channel=rc to v1.2.1-rc.1");
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(rc121.join("hypr-computer-daemon")).unwrap(),
        "rc channel must upgrade from v1.2.0 to v1.2.1-rc.1"
    );
}

#[test]
fn install_sh_edge_persists_channel_installs_build_version_and_switches_back_to_stable() {
    let lab = Lab::for_installer();
    let server = FakeReleasesServer::start();
    let xdg_config = lab.env.path("xdg-config");

    server.publish(
        &lab,
        "edge",
        &[],
        "edge_legacy",
        Some("1.6.0-edge.0000001"),
        false,
    );
    server.publish(
        &lab,
        "edge-99-1234567",
        &[],
        "edge99",
        Some("1.6.0-edge.1234567"),
        false,
    );
    let edge100 = server.publish(
        &lab,
        "edge-100-abcdef1",
        &[],
        "edge100",
        Some("1.6.0-edge.abcdef1"),
        false,
    );
    server.publish(
        &lab,
        "edge-999-draft00",
        &[],
        "edge_draft",
        Some("1.7.0-edge.draft00"),
        false,
    );
    let stable = server.publish(&lab, "v1.7.0", &[], "stable170", None, true);

    // Out-of-order releases including draft edge, stable v1.7.0, malformed edge tag,
    // legacy bare `edge`, and lower-run `edge-99-*` (with tricky escaped JSON in body).
    // Numeric run ordering must pick `edge-100-abcdef1` over `edge-99-1234567` and `edge`.
    server.set_api_json(serde_json::json!([
        {
            "tag_name": "edge-999-draft00",
            "draft": true,
            "prerelease": true,
            "body": "draft edge release must be ignored"
        },
        {
            "tag_name": "v1.7.0",
            "draft": false,
            "prerelease": false,
            "body": "stable release"
        },
        {
            "tag_name": "edge-101-nothexz",
            "draft": false,
            "prerelease": true,
            "body": "non-hex sha must be ignored"
        },
        {
            "tag_name": "edge-99-1234567",
            "draft": false,
            "prerelease": true,
            "body": "mentions \"tag_name\": \"edge-888-fffffff\" and \"draft\": true in notes",
            "assets": [{"name": "asset.tar.gz", "uploader": {"login": "bot"}}]
        },
        {
            "tag_name": "edge",
            "draft": false,
            "prerelease": true,
            "body": "legacy frozen bare edge tag"
        },
        {
            "tag_name": "edge-100-abcdef1",
            "draft": false,
            "prerelease": true,
            "body": "newest published immutable edge build"
        }
    ]));

    // 1. Fresh install on edge channel queries releases API and picks edge-100-abcdef1.
    let ran = run_install_http(
        &lab,
        &server,
        &repo().join("install.sh"),
        &xdg_config,
        &["--yes", "--no-system", "--clients=none", "--channel=edge"],
    );
    ran.assert_ok("install --channel=edge");

    assert!(
        server.requests().iter().any(|r| r.starts_with("/api/")),
        "edge install must query releases API: {:?}",
        server.requests()
    );
    assert!(
        server
            .requests()
            .iter()
            .any(|r| r.starts_with("/releases/download/edge-100-abcdef1/")),
        "edge install must download edge-100-abcdef1: {:?}",
        server.requests()
    );
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(edge100.join("hypr-computer-daemon")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(lab.lib().join("build-version"))
            .unwrap()
            .trim(),
        "1.6.0-edge.abcdef1"
    );
    assert_eq!(
        fs::read_to_string(xdg_config.join("hypr-computer/channel"))
            .unwrap()
            .trim(),
        "edge"
    );
    let link = lab.home().join(".local/bin/hypr-computer");
    let v1 = run_version_cmd(&lab, &link, &xdg_config);
    v1.assert_ok("version on edge 100");
    assert_eq!(v1.stdout.trim(), "1.6.0-edge.abcdef1 (edge)");

    // 2. Newer immutable edge build: plain --update follows persisted `edge` channel.
    let edge101 = server.publish(
        &lab,
        "edge-101-fedcba9",
        &[],
        "edge101",
        Some("1.7.0-edge.fedcba9"),
        false,
    );
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-101-fedcba9", "draft": false, "prerelease": true},
        {"tag_name": "edge-100-abcdef1", "draft": false, "prerelease": true},
        {"tag_name": "edge-99-1234567", "draft": false, "prerelease": true},
        {"tag_name": "edge", "draft": false, "prerelease": true},
        {"tag_name": "v1.7.0", "draft": false, "prerelease": false}
    ]));
    server.clear_requests();

    let upd = run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--update"],
    );
    upd.assert_ok("update on persisted edge channel");
    assert!(
        server.requests().iter().any(|r| r.starts_with("/api/")),
        "persisted edge update must query releases API: {:?}",
        server.requests()
    );
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(edge101.join("hypr-computer-daemon")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(lab.lib().join("build-version"))
            .unwrap()
            .trim(),
        "1.7.0-edge.fedcba9"
    );
    let v2 = run_version_cmd(&lab, &link, &xdg_config);
    v2.assert_ok("version on edge 101");
    assert_eq!(v2.stdout.trim(), "1.7.0-edge.fedcba9 (edge)");

    // 3. Switch back to stable: clears stale build-version and persists `stable`.
    let sw = run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--update", "--channel=stable"],
    );
    sw.assert_ok("switch edge -> stable");
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(stable.join("hypr-computer-daemon")).unwrap()
    );
    assert!(
        !lab.lib().join("build-version").exists(),
        "switching edge -> stable must remove stale $LIB/build-version"
    );
    assert_eq!(
        fs::read_to_string(xdg_config.join("hypr-computer/channel"))
            .unwrap()
            .trim(),
        "stable"
    );
    let v3 = run_version_cmd(&lab, &link, &xdg_config);
    v3.assert_ok("version after switching back to stable");
    assert_eq!(v3.stdout.trim(), workspace_version());

    // 4. Uninstall removes the saved channel file cleanly.
    let un = run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--uninstall", "--yes"],
    );
    un.assert_ok("uninstall after channel install");
    assert!(
        !xdg_config.join("hypr-computer/channel").exists(),
        "--uninstall must remove saved channel file"
    );
}

#[test]
fn install_sh_edge_falls_back_to_legacy_tag_and_errors_when_no_edge_release_exists() {
    let lab = Lab::for_installer();
    let server = FakeReleasesServer::start();
    let xdg_config = lab.env.path("xdg-config");

    // 1. No published edge release (only stable, rc, and a draft edge) -> clean error.
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-200-deadbee", "draft": true, "prerelease": true},
        {"tag_name": "v1.7.0-rc.1", "draft": false, "prerelease": true},
        {"tag_name": "v1.7.0", "draft": false, "prerelease": false}
    ]));
    let missing = run_install_http(
        &lab,
        &server,
        &repo().join("install.sh"),
        &xdg_config,
        &["--yes", "--no-system", "--clients=none", "--channel=edge"],
    );
    assert!(
        !missing.success(),
        "edge install must fail cleanly when no published edge release exists\n{}",
        missing.said()
    );
    assert!(
        missing.stderr.contains("no release found for channel edge"),
        "expected clear error naming edge channel:\n{}",
        missing.said()
    );
    assert!(
        !xdg_config.join("hypr-computer/channel").exists(),
        "failed edge install must not persist channel file"
    );

    // 2. Only legacy frozen bare `edge` tag published -> cleanly falls back to `edge`.
    let legacy = server.publish(
        &lab,
        "edge",
        &[],
        "edge_legacy_only",
        Some("1.6.0-edge.4bea410"),
        false,
    );
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge", "draft": false, "prerelease": true},
        {"tag_name": "v1.7.0", "draft": false, "prerelease": false}
    ]));
    let ok = run_install_http(
        &lab,
        &server,
        &repo().join("install.sh"),
        &xdg_config,
        &["--yes", "--no-system", "--clients=none", "--channel=edge"],
    );
    ok.assert_ok("fallback to legacy bare edge tag");
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(legacy.join("hypr-computer-daemon")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(lab.lib().join("build-version"))
            .unwrap()
            .trim(),
        "1.6.0-edge.4bea410"
    );
}

#[test]
fn install_sh_rejects_invalid_channel_and_conflicting_flags() {
    let lab = Lab::for_installer();
    let server = FakeReleasesServer::start();
    let xdg_config = lab.env.path("xdg-config");
    let script = repo().join("install.sh");

    let cases: &[&[&str]] = &[
        &["--yes", "--channel=nightly"],
        &["--yes", "--channel="],
        &["--yes", "--channel"],
        &["--yes", "--channel=rc", "--ref=v1.6.0"],
        &["--yes", "--pre", "--ref=v1.6.0"],
        &["--yes", "--channel=edge", "--pre"],
        &["--uninstall", "--yes", "--channel=rc"],
        &["--uninstall", "--yes", "--pre"],
    ];
    for args in cases {
        let ran = run_install_http(&lab, &server, &script, &xdg_config, args);
        assert_eq!(
            ran.code,
            Some(2),
            "install.sh {args:?} should exit 2\n{}",
            ran.said()
        );
    }
    assert!(
        !xdg_config.join("hypr-computer/channel").exists(),
        "rejected invocations must not write channel file"
    );
}

#[test]
fn install_sh_failed_update_rolls_back_channel_file_and_build_version() {
    let lab = Lab::for_installer();
    let server = FakeReleasesServer::start();
    let xdg_config = lab.env.path("xdg-config");

    // Case A: fresh stable install (no channel file), then failed update to broken edge.
    let stable = server.publish(&lab, "v1.6.0", &[], "stable_ok", None, true);
    server.publish(
        &lab,
        "edge-10-deadbee",
        &["hypr-computer-daemon"],
        "edge_broken",
        Some("1.6.0-edge.deadbee"),
        false,
    );
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-10-deadbee", "draft": false, "prerelease": true},
        {"tag_name": "v1.6.0", "draft": false, "prerelease": false}
    ]));

    run_install_http(
        &lab,
        &server,
        &repo().join("install.sh"),
        &xdg_config,
        &["--yes", "--no-system", "--clients=none"],
    )
    .assert_ok("initial stable install");

    let failed1 = run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--update", "--channel=edge"],
    );
    assert!(
        !failed1.success(),
        "broken edge update must fail self-check\n{}",
        failed1.said()
    );
    assert!(
        !xdg_config.join("hypr-computer/channel").exists(),
        "failed update from absent channel file must roll back channel file"
    );
    assert!(
        !lab.lib().join("build-version").exists(),
        "failed edge update must roll back build-version"
    );
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(stable.join("hypr-computer-daemon")).unwrap(),
        "previous stable binary must be restored"
    );

    // Case B: working edge install, then failed update to broken stable.
    let edge_ok = server.publish(
        &lab,
        "edge-11-1111111",
        &[],
        "edge_ok",
        Some("1.6.0-edge.1111111"),
        false,
    );
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-11-1111111", "draft": false, "prerelease": true},
        {"tag_name": "edge-10-deadbee", "draft": false, "prerelease": true},
        {"tag_name": "v1.6.0", "draft": false, "prerelease": false}
    ]));
    run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--update", "--channel=edge"],
    )
    .assert_ok("upgrade to working edge");

    server.publish(
        &lab,
        "v1.6.1",
        &["hypr-computer-daemon"],
        "stable_broken",
        None,
        true,
    );
    let failed2 = run_install_http(
        &lab,
        &server,
        &lab.lib().join("install.sh"),
        &xdg_config,
        &["--update", "--channel=stable"],
    );
    assert!(
        !failed2.success(),
        "broken stable update must fail self-check\n{}",
        failed2.said()
    );
    assert_eq!(
        fs::read_to_string(xdg_config.join("hypr-computer/channel"))
            .unwrap()
            .trim(),
        "edge",
        "failed channel switch must restore previous channel file"
    );
    assert_eq!(
        fs::read_to_string(lab.lib().join("build-version"))
            .unwrap()
            .trim(),
        "1.6.0-edge.1111111",
        "failed edge -> stable switch must restore previous build-version"
    );
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(edge_ok.join("hypr-computer-daemon")).unwrap(),
        "previous edge binary must be restored"
    );
}

#[test]
fn install_sh_relative_xdg_config_home_falls_back_to_home_config() {
    let lab = Lab::for_installer();
    let server = FakeReleasesServer::start();
    let cwd = lab.env.path("cwd");
    fs::create_dir_all(&cwd).unwrap();
    let rel_xdg = Path::new("relative-xdg-cfg");

    let edge1 = server.publish(
        &lab,
        "edge-10-e59af91",
        &[],
        "edge_rel1",
        Some("1.6.0-edge.e59af91"),
        false,
    );
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-10-e59af91", "draft": false, "prerelease": true}
    ]));

    let mut cmd = lab.installer_command(Path::new("bash"));
    cmd.current_dir(&cwd)
        .env("HYPR_COMPUTER_RELEASES", server.releases_url())
        .env("HYPR_COMPUTER_RELEASES_API", server.api_url())
        .env("XDG_CONFIG_HOME", rel_xdg)
        .arg(repo().join("install.sh"))
        .args(["--yes", "--no-system", "--clients=none", "--channel=edge"]);
    lab.run(cmd, INSTALL_TIMEOUT)
        .assert_ok("install with relative XDG_CONFIG_HOME");

    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(edge1.join("hypr-computer-daemon")).unwrap()
    );
    let home_channel = lab.home().join(".config/hypr-computer/channel");
    assert_eq!(
        fs::read_to_string(&home_channel).unwrap().trim(),
        "edge",
        "relative XDG_CONFIG_HOME must fall back to $HOME/.config/hypr-computer/channel"
    );
    assert!(
        !cwd.join(rel_xdg).join("hypr-computer/channel").exists(),
        "install.sh must not write channel file under a relative XDG_CONFIG_HOME"
    );

    let link = lab.home().join(".local/bin/hypr-computer");
    let mut ver_cmd = lab.command(&link);
    ver_cmd
        .current_dir(&cwd)
        .env("XDG_CONFIG_HOME", rel_xdg)
        .arg("version");
    let ver = lab.run(ver_cmd, Duration::from_secs(10));
    ver.assert_ok("version with relative XDG_CONFIG_HOME");
    assert_eq!(ver.stdout.trim(), "1.6.0-edge.e59af91 (edge)");

    let edge2 = server.publish(
        &lab,
        "edge-11-abcdef0",
        &[],
        "edge_rel2",
        Some("1.6.0-edge.abcdef0"),
        false,
    );
    server.set_api_json(serde_json::json!([
        {"tag_name": "edge-11-abcdef0", "draft": false, "prerelease": true},
        {"tag_name": "edge-10-e59af91", "draft": false, "prerelease": true}
    ]));
    let mut upd_cmd = lab.installer_command(Path::new("bash"));
    upd_cmd
        .current_dir(&cwd)
        .env("HYPR_COMPUTER_RELEASES", server.releases_url())
        .env("HYPR_COMPUTER_RELEASES_API", server.api_url())
        .env("XDG_CONFIG_HOME", rel_xdg)
        .arg(lab.lib().join("install.sh"))
        .args(["--update"]);
    lab.run(upd_cmd, INSTALL_TIMEOUT)
        .assert_ok("update with relative XDG_CONFIG_HOME");
    assert_eq!(
        fs::read(lab.lib().join("hypr-computer-daemon")).unwrap(),
        fs::read(edge2.join("hypr-computer-daemon")).unwrap(),
        "--update with relative XDG_CONFIG_HOME must read persisted channel from $HOME/.config"
    );

    let mut un_cmd = lab.installer_command(Path::new("bash"));
    un_cmd
        .current_dir(&cwd)
        .env("HYPR_COMPUTER_RELEASES", server.releases_url())
        .env("HYPR_COMPUTER_RELEASES_API", server.api_url())
        .env("XDG_CONFIG_HOME", rel_xdg)
        .arg(lab.lib().join("install.sh"))
        .args(["--uninstall", "--yes"]);
    lab.run(un_cmd, INSTALL_TIMEOUT)
        .assert_ok("uninstall with relative XDG_CONFIG_HOME");
    assert!(
        !home_channel.exists(),
        "--uninstall with relative XDG_CONFIG_HOME must remove $HOME/.config/hypr-computer/channel"
    );
}

// ---------------------------------------------------------------------------
// 3. CLI `hypr-computer update` & `hypr-computer version`
// ---------------------------------------------------------------------------

fn stub_install_lib(lab: &Lab) -> (PathBuf, PathBuf) {
    let dir = lab.binaries("cli-lib", &[], &[]);
    let record = lab.env.path("cli-install-args");
    fs::write(
        dir.join("install.sh"),
        format!("printf '%s\\n' \"$@\" > '{}'\nexit 0\n", record.display()),
    )
    .unwrap();
    (dir, record)
}

fn read_recorded(record: &Path) -> Vec<String> {
    fs::read_to_string(record)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn cli_update_validates_and_forwards_channel_flags() {
    let lab = Lab::new();
    let (dir, record) = stub_install_lib(&lab);
    let cli = dir.join("hypr-computer");

    let valid_cases: &[(&[&str], &[&str])] = &[
        (
            &["update", "--channel=edge", "--restart"],
            &["--update", "--channel=edge", "--restart"],
        ),
        (
            &["update", "--channel", "rc", "--dry-run"],
            &["--update", "--channel=rc", "--dry-run"],
        ),
        (
            &["update", "--pre", "--yes"],
            &["--update", "--channel=rc", "--yes"],
        ),
        (
            &["update", "--channel=rc", "--pre"],
            &["--update", "--channel=rc"],
        ),
        (
            &["update", "--channel=stable"],
            &["--update", "--channel=stable"],
        ),
    ];
    for (args, expected) in valid_cases {
        let _ = fs::remove_file(&record);
        let mut cmd = lab.command(&cli);
        cmd.args(*args);
        let ran = lab.run(cmd, Duration::from_secs(10));
        ran.assert_ok(&format!("hypr-computer {args:?}"));
        assert_eq!(
            read_recorded(&record),
            *expected,
            "forwarded args mismatch for {args:?}"
        );
    }

    let invalid_cases: &[&[&str]] = &[
        &["update", "--channel=nightly"],
        &["update", "--channel", "beta"],
        &["update", "--channel"],
        &["update", "--channel=rc", "--ref=v1.6.0"],
        &["update", "--pre", "--ref=v1.6.0"],
        &["update", "--pre", "--channel=edge"],
    ];
    for args in invalid_cases {
        let _ = fs::remove_file(&record);
        let mut cmd = lab.command(&cli);
        cmd.args(*args);
        let ran = lab.run(cmd, Duration::from_secs(10));
        assert_eq!(
            ran.code,
            Some(2),
            "hypr-computer {args:?} should exit 2\n{}",
            ran.said()
        );
        assert!(
            !record.exists(),
            "invalid update args {args:?} must not invoke install.sh"
        );
    }
}

#[test]
fn cli_version_displays_stable_rc_and_edge_builds() {
    let lab = Lab::new();
    let dir = lab.binaries("ver-lib", &[], &[]);
    let bin = lab.home().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let link = bin.join("hypr-computer");
    std::os::unix::fs::symlink(dir.join("hypr-computer"), &link).unwrap();
    let xdg_config = lab.env.path("ver-xdg-config");

    // 1. Default stable (no build-version, no channel file).
    let ran = run_version_cmd(&lab, &link, &xdg_config);
    ran.assert_ok("version default stable");
    assert_eq!(ran.stdout.trim(), workspace_version());

    // 2. Saved channel = stable -> unchanged output.
    fs::create_dir_all(xdg_config.join("hypr-computer")).unwrap();
    fs::write(xdg_config.join("hypr-computer/channel"), "stable\n").unwrap();
    let ran = run_version_cmd(&lab, &link, &xdg_config);
    ran.assert_ok("version explicit stable");
    assert_eq!(ran.stdout.trim(), workspace_version());

    // 3. Saved channel = rc -> appends (rc).
    fs::write(xdg_config.join("hypr-computer/channel"), "rc\n").unwrap();
    let ran = run_version_cmd(&lab, &link, &xdg_config);
    ran.assert_ok("version rc channel");
    assert_eq!(ran.stdout.trim(), format!("{} (rc)", workspace_version()));

    // 4. Sibling build-version with rc tag.
    fs::write(dir.join("build-version"), "1.7.0-rc.1\n").unwrap();
    let ran = run_version_cmd(&lab, &link, &xdg_config);
    ran.assert_ok("version rc build-version");
    assert_eq!(ran.stdout.trim(), "1.7.0-rc.1 (rc)");

    // 5. Sibling build-version with edge tag (invoked via symlink on PATH).
    fs::write(xdg_config.join("hypr-computer/channel"), "edge\n").unwrap();
    fs::write(dir.join("build-version"), "1.6.0-edge.e59af91\n").unwrap();
    let ran = run_version_cmd(&lab, &link, &xdg_config);
    ran.assert_ok("version edge build-version");
    assert_eq!(ran.stdout.trim(), "1.6.0-edge.e59af91 (edge)");
}

#[test]
fn cli_help_documents_channels() {
    let lab = Lab::new();
    let mut cmd = lab.command(&support::bin("hypr-computer"));
    cmd.arg("--help");
    let ran = lab.run(cmd, Duration::from_secs(10));
    ran.assert_ok("hypr-computer --help");
    assert!(
        ran.stdout.contains("--channel") && ran.stdout.contains("--pre"),
        "help text should document --channel and --pre\n{}",
        ran.said()
    );
}
