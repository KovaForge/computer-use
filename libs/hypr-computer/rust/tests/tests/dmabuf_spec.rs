//! #38: on the GPU path, apps share GPU buffers with the screen over
//! linux-dmabuf (Chromium's GPU compositing among them), and their frames
//! show exactly; on pixman, linux-dmabuf isn't offered. Written from the spec
//! alone; the interface is in `spec38/mod.rs`.
#![forbid(unsafe_code)]

#[path = "../spec38/mod.rs"]
mod spec38;
#[path = "../support/mod.rs"]
mod support;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use spec38::{
    BLUE, DmabufApp, Group, RED, RENDER_NODE, RENDERER, Screen, assert_halves, chromium,
    first_render_node, gpu_leg, not_a_gpu,
};
use support::Env;
use support::app::App;

fn path(s: &str) -> &Path {
    Path::new(s)
}

/// The colours `hc-test-app` turns on its first few inputs (see its
/// `input_seen`): the whole window one colour.
fn input_colours() -> Vec<[u8; 3]> {
    (1..=20u32)
        .map(|n| {
            let shade = |a: u32, b: u32| ((n * a + b) % 256) as u8;
            [shade(67, 30), shade(131, 60), shade(29, 90)]
        })
        .collect()
}

// Software: runs everywhere, CI included.

#[test]
fn on_pixman_linux_dmabuf_is_not_offered_and_nothing_is_counted() {
    let env = Env::new();
    let bad = not_a_gpu(&env);
    let cases: [(&str, Vec<(&str, &Path)>); 2] = [
        ("forced pixman", vec![(RENDERER, path("pixman"))]),
        (
            "auto fallen back",
            vec![(RENDERER, path("auto")), (RENDER_NODE, bad.as_path())],
        ),
    ];
    for (n, (what, vars)) in cases.into_iter().enumerate() {
        let mut screen = Screen::start(&env, &format!("s{n}"), &vars).up();
        assert_eq!(screen.renderer(), "pixman", "{what}");

        let mut app = DmabufApp::start(&env, &screen.socket, RED, BLUE, &bad);
        assert!(
            !app.wait_exit(),
            "{what}: the dmabuf app ran without linux-dmabuf"
        );
        assert_eq!(
            app.log.wait_for("dmabuf")["advertised"],
            false,
            "{what}: a pixman screen offered linux-dmabuf"
        );

        let _shm = App::paint_on(&env, &screen.socket, RED, BLUE);
        assert_halves(&screen.screenshot(), RED, BLUE, what);
        assert_eq!(
            screen.dmabuf_commits(),
            0,
            "{what}: shm commits counted as dmabuf"
        );
    }
}

// The GPU path: runs where there is a render node, or HC_REQUIRE_GPU=1.

#[test]
fn on_the_gpu_shared_memory_commits_are_not_counted_as_dmabuf() {
    if !gpu_leg("on_the_gpu_shared_memory_commits_are_not_counted_as_dmabuf") {
        return;
    }
    let env = Env::new();
    let mut screen = Screen::start(&env, "s", &[(RENDERER, path("gles"))]).up();
    let _app = App::paint_on(&env, &screen.socket, RED, BLUE);
    assert_halves(&screen.screenshot(), RED, BLUE, "an shm app on gles");
    assert_eq!(screen.dmabuf_commits(), 0);
}

#[test]
fn on_the_gpu_an_apps_dmabuf_frames_reach_the_screen_with_exact_colours() {
    if !gpu_leg("on_the_gpu_an_apps_dmabuf_frames_reach_the_screen_with_exact_colours") {
        return;
    }
    let env = Env::new();
    let node = first_render_node();
    let mut screen = Screen::start(&env, "s", &[(RENDERER, path("gles"))]).up();
    assert_eq!(screen.dmabuf_commits(), 0, "before any app");

    let app = DmabufApp::start(&env, &screen.socket, RED, BLUE, &node);
    let offered = app.log.wait_for("dmabuf");
    assert_eq!(
        offered["advertised"], true,
        "gles didn't offer linux-dmabuf: {offered}"
    );
    app.log.wait_for("ready");
    let first = screen.dmabuf_commits();
    assert!(
        first >= 1,
        "the app's dmabuf commit wasn't counted ({offered})"
    );
    assert_halves(
        &screen.screenshot(),
        RED,
        BLUE,
        "the app's first dmabuf frame",
    );

    // Input makes it draw again, one colour all over, in a new GPU buffer.
    screen.click(640, 400);
    let colours = input_colours();
    let shot = screen.screenshot_until(Duration::from_secs(5), |shot| {
        let c = shot.pixel(0, 0);
        colours.contains(&c) && shot.pixel(1279, 799) == c
    });
    let colour = shot.pixel(0, 0);
    assert!(
        colours.contains(&colour),
        "after a click the screen shows {colour:?}, not one of the app's input colours"
    );
    assert_halves(
        &shot,
        colour,
        colour,
        "the app's dmabuf frame after a click",
    );
    assert!(
        screen.dmabuf_commits() > first,
        "the new frame's dmabuf commit wasn't counted"
    );
}

/// The agent's browser on the GPU path: Chromium composites on the GPU and
/// hands the screen GPU buffers, and its page shows.
#[test]
fn on_the_gpu_chromium_shares_gpu_buffers_with_the_screen() {
    if !gpu_leg("on_the_gpu_chromium_shares_gpu_buffers_with_the_screen") {
        return;
    }
    let browser = chromium().expect("the GPU leg needs Chromium on PATH");
    let env = Env::new();
    let mut screen = Screen::start(&env, "s", &[(RENDERER, path("gles"))]).up();

    let mut cmd = Command::new(&browser);
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", env.path("home"))
        .env("XDG_RUNTIME_DIR", env.runtime_dir())
        .env("WAYLAND_DISPLAY", &screen.socket)
        .arg("--ozone-platform=wayland")
        .arg(format!("--user-data-dir={}", env.path("profile").display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--password-store=basic",
            "--app=data:text/html,<body style='margin:0;background:%23d02020'></body>",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(env.path("chromium.stderr")).unwrap());
    let _chromium = Group::spawn(cmd);

    let end = Instant::now() + Duration::from_secs(30);
    let mut dmabuf = 0;
    while Instant::now() < end {
        dmabuf = screen.dmabuf_commits();
        let centre = screen.screenshot().pixel(640, 500);
        if dmabuf > 0 && centre.iter().zip(RED).all(|(a, b)| a.abs_diff(b) <= 2) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let centre = screen.screenshot().pixel(640, 500);
    panic!(
        "after 30 s Chromium had made {dmabuf} dmabuf commits and the page's middle is \
         {centre:?}, not {RED:?}; its stderr:\n{}",
        std::fs::read_to_string(env.path("chromium.stderr")).unwrap_or_default()
    );
}
