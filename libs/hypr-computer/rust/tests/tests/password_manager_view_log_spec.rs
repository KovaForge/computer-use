//! #140 (#39's safety rules): a password manager never shows anywhere the
//! agent's screen is shown, not only in the agent's screenshots
//! (password_manager_spec has those). While password-manager windows keep
//! appearing on the agent's screen, the user's live view of it never shows
//! one, and neither does any screenshot saved with the action log
//! (`[log] screenshots = true`, #34): both show what the agent's screenshot
//! shows, with the vault filtered out. Uses the live-view tests' fake
//! desktop (view_support/) and the shared helpers (support/).
//!
//! Every password manager here is a copy of hc-test-app painted all white,
//! a colour nothing else on the screen has, started straight on the screen
//! as an app there might start a prompt (#31: one is known by its program's
//! file name or its window's app id).
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use support::Image;
use support::app::{App, hex, program};
use view_support::{Desktop, VIEWS_WORKSPACE};

const SECRET: [u8; 3] = [0xff, 0xff, 0xff];
const GREEN: [u8; 3] = [0x00, 0xaa, 0x00];
const BLUE: [u8; 3] = [0x00, 0x00, 0xff];
/// How many white pixels make a password manager seen.
const SEEN: usize = 100;

fn is_secret(p: [u8; 3]) -> bool {
    p.iter().zip(SECRET).all(|(a, b)| a.abs_diff(b) <= 16)
}

/// How many pixels of a `width` by `height` picture are white.
fn secret_pixels(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> usize {
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|&(x, y)| is_secret(pixel(x, y)))
        .count()
}

/// Every PNG file under `dir`.
fn pngs_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            found.extend(pngs_under(&path));
        } else if path.extension().is_some_and(|e| e == "png") {
            found.push(path);
        }
    }
    found
}

/// A copy of hc-test-app at `bin/<name>`.
fn app_named(desk: &Desktop, name: &str) -> PathBuf {
    let dir = desk.env.path("bin");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    if !path.exists() {
        fs::copy(program(), &path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

struct Reaped(Vec<Child>);

impl Drop for Reaped {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn the_live_view_and_saved_screenshots_never_show_a_password_manager() {
    let desk = Desktop::new();
    let config = desk.env.path("home/.config/hypr-computer");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "[log]\nscreenshots = true\n").unwrap();
    let daemon = desk.start_daemon();
    desk.hypr.user_shows_workspace(VIEWS_WORKSPACE);
    let mut agent = desk.agent("alpha");
    let notes = App::paint(&desk.env, 1, GREEN, BLUE);
    let view = desk.wait_for_views(1, &daemon)[0]
        .address
        .clone()
        .expect("the view has no address");
    view_support::wait_until_view_shows(&desk, &mut agent, &view, support::TIMEOUT)
        .unwrap_or_else(|e| panic!("the view never showed the screen: {e}"));

    let socket = desk.screen(1);
    let vault = app_named(&desk, "keepassxc");
    let innocent = app_named(&desk, "helper");
    let logs: Vec<PathBuf> = (0..10)
        .map(|i| desk.env.path(&format!("vault-{i}.log")))
        .collect();
    // Each start is watched before the next: at least two captures of the
    // view and a screenshot after it, however slow the machine (a fixed time
    // window gave a slow one too few).
    let mut started = Vec::new();
    let (mut views, mut shots) = (0, 0);
    let look = |views: &mut usize, shots: &mut usize, agent: &mut support::Shim| {
        if let Ok(picture) = desk.host.capture(&view) {
            *views += 1;
            let seen = secret_pixels(picture.width, picture.height, |x, y| picture.pixel(x, y));
            assert!(
                seen < SEEN,
                "the live view showed a password manager ({seen} of its pixels), capture \
                 {views}\n{}",
                desk.report(&daemon)
            );
        }
        if views.is_multiple_of(4) {
            let shot: Image = agent.screenshot();
            *shots += 1;
            let seen = secret_pixels(shot.width, shot.height, |x, y| shot.pixel(x, y));
            assert!(seen < SEEN, "screenshot {shots} showed a password manager");
        }
    };
    for (i, log) in logs.iter().enumerate() {
        // Every other one is known by its app id, not its program.
        let (program, extra): (&Path, &[&str]) = if i % 2 == 0 {
            (&vault, &[])
        } else {
            (&innocent, &["--app-id", "org.keepassxc.KeePassXC"])
        };
        let child = std::process::Command::new(program)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("WAYLAND_DISPLAY", &socket)
            .args(["--top", &hex(SECRET), "--bottom", &hex(SECRET), "--log"])
            .arg(log)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        started.push(child);
        let (since, from) = (Instant::now(), views);
        let end = since + support::TIMEOUT;
        while (views < from + 2 || since.elapsed() < Duration::from_millis(250))
            && Instant::now() < end
        {
            look(&mut views, &mut shots, &mut agent);
        }
        let shot: Image = agent.screenshot();
        shots += 1;
        let seen = secret_pixels(shot.width, shot.height, |x, y| shot.pixel(x, y));
        assert!(seen < SEEN, "screenshot {shots} showed a password manager");
    }
    let children = Reaped(started);
    assert!(views >= 20, "only {views} captures of the view were made");
    agent.screenshot();
    shots += 1;

    let log_dir = desk.env.path("home/.local/state/hypr-computer/log");
    let end = Instant::now() + support::TIMEOUT;
    while pngs_under(&log_dir).len() < shots && Instant::now() < end {
        thread::sleep(Duration::from_millis(50));
    }
    let saved = pngs_under(&log_dir);
    let ok = saved.len() >= shots;
    assert!(
        ok,
        "with screenshots on, each of the {shots} screenshots is saved: {saved:?}"
    );
    for path in &saved {
        let shot = Image::from_png(&fs::read(path).unwrap());
        let seen = secret_pixels(shot.width, shot.height, |x, y| shot.pixel(x, y));
        assert!(
            seen < SEEN,
            "the saved screenshot {} shows a password manager ({seen} of its pixels)",
            path.display()
        );
    }
    drop(children);
    drop(notes);
}
