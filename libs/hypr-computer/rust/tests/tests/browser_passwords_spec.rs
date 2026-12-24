//! #140 (#39's safety rules): the agent's browser never offers or fills
//! saved passwords. Decision recorded in #140: in a fresh profile or a
//! named one (#33), the browser runs with password saving off, and a login
//! page doesn't autofill even when the profile has a password saved for it
//! (the user saved one while signing in by hand, say). Uses #33's helpers
//! (spec33/), with this machine's Chromium.
//!
//! The interface these tests assume, besides #33's (spec33/mod.rs):
//! - A login page opened with `open_url` in a profile that has a password
//!   saved for it shows its fields empty: no username, no password, before
//!   or after the agent clicks on the page.
//! - Once the agent's browser has run on a profile, the profile's own
//!   "Offer to save passwords" setting (Chromium's `credentials_enable_service`
//!   preference, in `Default/Preferences`) is off.
//!
//! The saved password is put in the profile's `Login Data` as Chromium
//! keeps it with `--password-store=basic` (how the daemon starts it): a
//! `logins` row whose `password_value` is "v10" and the password in
//! AES-128-CBC under the fixed "peanuts" key. So that a broken seed can't
//! pass the test, the same profile is first shown to fill in a plain
//! Chromium started on the agent's screen.
//!
//! This needs Chromium, `sqlite3` and `openssl`. Without them it passes
//! with a SKIPPED note, except where `$CI` is set: there it fails.
#![forbid(unsafe_code)]

#[path = "../spec33/mod.rs"]
mod spec33;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use spec33::web::Page;
use spec33::{TIMEOUT, World, new_profile, wait_until};

const USER: &str = "agent-must-not-see";
const PASSWORD: &str = "hunter2-saved";

/// Whether to go on: Chromium, sqlite3 and openssl are here. Without them,
/// the test passes with a note, but fails under CI, which must run it.
fn tools_or_skip(world: &World) -> bool {
    let missing: Vec<&str> = ["sqlite3", "openssl"]
        .into_iter()
        .filter(|t| !on_path(t))
        .collect();
    let found = world.has_browser() && missing.is_empty();
    if !found {
        assert!(
            std::env::var_os("CI").is_none(),
            "this CI machine lacks Chromium or {missing:?}: this test must run there"
        );
        eprintln!("SKIPPED: this machine lacks Chromium or {missing:?}");
    }
    found
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Runs `program` with `args`, feeding it `input`; its stdout, which must
/// come with success.
fn run(program: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("can't run {program}: {e}"));
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// `password` as Chromium keeps it with `--password-store=basic`.
fn encrypted(password: &str) -> Vec<u8> {
    let key = run(
        "openssl",
        &[
            "kdf",
            "-keylen",
            "16",
            "-kdfopt",
            "digest:SHA1",
            "-kdfopt",
            "pass:peanuts",
            "-kdfopt",
            "salt:saltysalt",
            "-kdfopt",
            "iter:1",
            "PBKDF2",
        ],
        b"",
    );
    let key: String = String::from_utf8_lossy(&key)
        .chars()
        .filter(char::is_ascii_hexdigit)
        .collect();
    let iv = "20".repeat(16);
    let mut value = b"v10".to_vec();
    value.extend(run(
        "openssl",
        &["enc", "-aes-128-cbc", "-K", &key, "-iv", &iv],
        password.as_bytes(),
    ));
    value
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sql_text(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Chromium, started on its own on `profile` with `args`, until it has
/// made the profile's files; then it is ended.
fn make_profile_files(real: &Path, profile: &Path) {
    let mut chromium = Command::new(real)
        .args([
            "--headless=new",
            "--no-first-run",
            "--password-store=basic",
            "--disable-gpu",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let db = profile.join("Default/Login Data");
    let made = wait_until(TIMEOUT, || db.exists());
    thread::sleep(Duration::from_secs(2));
    let _ = chromium.kill();
    let _ = chromium.wait();
    assert!(made, "Chromium never made {}", db.display());
}

/// Saves `USER`/`PASSWORD` for the form at `form` (posting to `action`)
/// in `profile`, as Chromium's own password manager would.
fn save_password(profile: &Path, form: &str, action: &str, realm: &str) {
    let db = profile.join("Default/Login Data");
    let db = db.to_str().unwrap();
    let columns = run("sqlite3", &[db, "PRAGMA table_info(logins);"], b"");
    let columns = String::from_utf8_lossy(&columns).into_owned();
    let mut names = Vec::new();
    let mut values = Vec::new();
    for line in columns.lines() {
        let f: Vec<&str> = line.split('|').collect();
        let (name, kind, pk) = (f[1], f[2].to_uppercase(), f[5] != "0");
        if pk {
            continue;
        }
        let value = match name {
            "origin_url" => sql_text(form),
            "action_url" => sql_text(action),
            "signon_realm" => sql_text(realm),
            "username_element" => sql_text("username"),
            "username_value" => sql_text(USER),
            "password_element" => sql_text("password"),
            "password_value" => format!("X'{}'", hex(&encrypted(PASSWORD))),
            "date_created" | "date_last_used" | "date_password_modified" => {
                "13370000000000000".to_owned()
            }
            _ if kind.contains("INT") => "0".to_owned(),
            _ if kind.contains("BLOB") => "X''".to_owned(),
            _ => "''".to_owned(),
        };
        names.push(name.to_owned());
        values.push(value);
    }
    let insert = format!(
        "INSERT INTO logins ({}) VALUES ({});",
        names.join(", "),
        values.join(", ")
    );
    run("sqlite3", &[db, &insert], b"");
}

/// The login page: its fields, and a script that reports what is in them
/// (the username, and the password's length) every 300 ms.
fn login_page() -> Page {
    Page::html(
        "<!doctype html><html><head><title>Sign in</title></head>\
         <body style=\"margin:0;height:100vh;background:#008080\">\
         <form action=\"/submit\" method=\"post\" style=\"padding:40px\">\
         <input id=\"u\" name=\"username\" autocomplete=\"username\">\
         <input id=\"p\" name=\"password\" type=\"password\" autocomplete=\"current-password\">\
         <input type=\"submit\" value=\"Sign in\"></form>\
         <script>setInterval(() => { new Image().src = '/report?u=' + \
         encodeURIComponent(u.value) + '&p=' + p.value.length + '&t=' + Date.now(); }, 300);\
         </script></body></html>",
    )
}

/// What the login page has reported so far: (username, password length).
fn reports(world: &World) -> Vec<(String, usize)> {
    world
        .web
        .requests()
        .into_iter()
        .filter_map(|r| {
            let query = r.path.strip_prefix("/report?")?.to_owned();
            let mut user = String::new();
            let mut len = 0;
            for pair in query.split('&') {
                match pair.split_once('=') {
                    Some(("u", v)) => user = v.to_owned(),
                    Some(("p", v)) => len = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
            Some((user, len))
        })
        .collect()
}

fn filled(reports: &[(String, usize)]) -> bool {
    reports.iter().any(|(u, p)| !u.is_empty() || *p > 0)
}

/// Clicks on the page, away from its fields: a user gesture, after which a
/// page may read what was filled in.
fn click_on_page(agent: &mut spec33::Shim) {
    agent.ok("click", json!({"x": 640, "y": 600}));
}

struct Ended(Child);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_saved_password_is_never_filled_in_and_saving_is_off() {
    let world = World::start();
    if !tools_or_skip(&world) {
        return;
    }
    let real: PathBuf = spec33::browser::find().unwrap();
    world.web.page("/form", login_page());
    let form = world.web.url("/form");
    let action = world.web.url("/submit");
    let realm = world.web.url("/");

    new_profile(&world.env, "work");
    let profile = world.env.profile("work");
    make_profile_files(&real, &profile);
    save_password(&profile, &form, &action, &realm);
    // The control: a copy of the profile, in a plain Chromium on the agent's
    // screen, fills the page in.
    let control = world.env.path("control-profile");
    let copied = Command::new("cp")
        .arg("-a")
        .arg(&profile)
        .arg(&control)
        .status()
        .unwrap();
    assert!(copied.success());

    let mut agent = world.agent();
    let screen = world
        .env
        .runtime_dir()
        .join("hypr-computer/screen-1/wayland");
    {
        let plain = Ended(
            Command::new(&real)
                .args([
                    "--ozone-platform=wayland",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--password-store=basic",
                ])
                .arg(format!("--user-data-dir={}", control.display()))
                .arg(&form)
                .env("WAYLAND_DISPLAY", &screen)
                .env("XDG_RUNTIME_DIR", world.env.runtime_dir())
                .env("HOME", world.env.home())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let ok = wait_until(TIMEOUT * 2, || {
            if !reports(&world).is_empty() {
                let _ = agent.call("click", json!({"x": 640, "y": 600}));
            }
            filled(&reports(&world))
        });
        assert!(
            ok,
            "the harness is broken: the saved password didn't fill in even in a plain Chromium, \
             so the test can't tell; the page reported {:?}",
            reports(&world).last()
        );
        drop(plain);
    }
    let before = reports(&world).len();

    agent.open_in_ok(&form, "work");
    click_on_page(&mut agent);
    thread::sleep(Duration::from_secs(4));
    click_on_page(&mut agent);
    thread::sleep(Duration::from_secs(2));
    let got = reports(&world)[before..].to_vec();
    assert!(
        got.len() >= 5,
        "the login page didn't report its fields in the agent's browser: {got:?}"
    );
    assert!(
        !filled(&got),
        "the agent's browser filled in the saved login: the page saw {:?}",
        got.iter().find(|(u, p)| !u.is_empty() || *p > 0)
    );

    // Once the session ends its browser writes the profile: saving is off.
    agent.close_stdin();
    world.wait_browsers_gone("after the agent left");
    let prefs = fs::read_to_string(profile.join("Default/Preferences")).unwrap_or_default();
    let prefs: Value = serde_json::from_str(&prefs).unwrap_or_default();
    assert_eq!(
        prefs["credentials_enable_service"],
        json!(false),
        "the agent's browser must run with saving passwords off: the profile's \
         credentials_enable_service is {}",
        prefs["credentials_enable_service"]
    );
}
