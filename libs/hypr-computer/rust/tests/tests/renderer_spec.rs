//! #38: the agent's screen renders with the GPU when one is usable, and falls
//! back to software by itself when not, saying which and why. Written from
//! the spec alone; the interface is in `spec38/mod.rs`.
#![forbid(unsafe_code)]

#[path = "../spec38/mod.rs"]
mod spec38;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::path::Path;
use std::time::Duration;

use spec38::{
    BLUE, RED, RENDER_NODE, RENDERER, Screen, Started, assert_halves, daemon_with, gpu_expected,
    gpu_leg, not_a_gpu, render_nodes, report_in,
};
use support::app::App;
use support::{Env, agent};
use view_support::probe::{Probe, Quadrants};
use view_support::{Desktop, VIEWS_WORKSPACE, wait_until_view_shows};

fn path(s: &str) -> &Path {
    Path::new(s)
}

/// The app's two colours on a screen started straight from its program.
fn shows_the_app(env: &Env, screen: &mut Screen, what: &str) {
    let _app = App::paint_on(env, &screen.socket, RED, BLUE);
    assert_halves(&screen.screenshot(), RED, BLUE, what);
}

// The software path and the fallback: these run everywhere, CI included.

#[test]
fn forced_pixman_renders_in_software_says_so_and_shows_the_exact_colours() {
    let env = Env::new();
    let mut screen = Screen::start(&env, "s", &[(RENDERER, path("pixman"))]).up();

    assert_eq!(screen.renderer(), "pixman");
    let report = report_in(&screen.stderr())
        .unwrap_or_else(|| panic!("no renderer line on stderr:\n{}", screen.stderr()));
    assert!(
        report.starts_with("hypr-computer-screen: renderer pixman ("),
        "{report}"
    );
    shows_the_app(&env, &mut screen, "forced pixman");
}

#[test]
fn under_auto_an_unusable_render_node_falls_back_to_pixman_and_says_why() {
    let env = Env::new();
    let plain_file = not_a_gpu(&env);
    let missing = env.path("no-such-render-node");
    for (n, node) in [plain_file, missing].into_iter().enumerate() {
        let name = format!("s{n}");
        let vars = [(RENDERER, path("auto")), (RENDER_NODE, node.as_path())];
        let mut screen = match Screen::start(&env, &name, &vars) {
            Started::Up(screen) => screen,
            Started::Exited { stderr, .. } => panic!(
                "with the render node {}, auto didn't fall back: the screen exited:\n{stderr}",
                node.display()
            ),
        };
        assert_eq!(
            screen.renderer(),
            "pixman",
            "render node {}",
            node.display()
        );
        let report = report_in(&screen.stderr())
            .unwrap_or_else(|| panic!("no renderer line on stderr:\n{}", screen.stderr()));
        assert!(
            report.starts_with("hypr-computer-screen: renderer pixman ("),
            "{report}"
        );
        assert!(
            report.contains(&node.display().to_string()),
            "the reason doesn't name the render node {}: {report}",
            node.display()
        );
        shows_the_app(
            &env,
            &mut screen,
            &format!("fallen back from {}", node.display()),
        );
    }
}

/// The daemon passes the switch to its screens, and the agent gets a working
/// screen with the fallback's reason in the daemon's log.
#[test]
fn an_agents_screen_with_an_unusable_gpu_still_works_and_the_daemons_log_says_why() {
    let env = Env::new();
    let node = not_a_gpu(&env);
    let daemon = daemon_with(
        &env,
        &[(RENDERER, path("auto")), (RENDER_NODE, node.as_path())],
    );
    let mut shim = agent(&env);

    let _app = App::paint(&env, 1, RED, BLUE);
    assert_halves(
        &shim.screenshot(),
        RED,
        BLUE,
        "the agent's fallen-back screen",
    );
    let log = daemon.log();
    let report = report_in(&log).unwrap_or_else(|| panic!("no renderer line in:\n{log}"));
    assert!(
        report.starts_with("hypr-computer-screen: renderer pixman ("),
        "{report}"
    );
    assert!(report.contains(&node.display().to_string()), "{report}");
}

#[test]
fn forced_gles_on_an_unusable_render_node_refuses_to_start_and_says_why() {
    let env = Env::new();
    let node = not_a_gpu(&env);
    let vars = [(RENDERER, path("gles")), (RENDER_NODE, node.as_path())];
    match Screen::start(&env, "s", &vars) {
        Started::Up(mut screen) => panic!(
            "forced gles on a plain file started anyway, rendering with {}",
            screen.renderer()
        ),
        Started::Exited { success, stderr } => {
            assert!(!success, "it exited, but with success:\n{stderr}");
            assert!(
                stderr.contains(&node.display().to_string()),
                "its stderr doesn't name the render node:\n{stderr}"
            );
        }
    }
}

#[test]
fn an_unknown_renderer_is_refused_naming_the_ones_there_are() {
    let env = Env::new();
    match Screen::start(&env, "s", &[(RENDERER, path("vulkan"))]) {
        Started::Up(mut screen) => panic!(
            "HYPR_COMPUTER_RENDERER=vulkan started anyway, rendering with {}",
            screen.renderer()
        ),
        Started::Exited { success, stderr } => {
            assert!(!success, "it exited, but with success:\n{stderr}");
            for word in ["vulkan", "auto", "gles", "pixman"] {
                assert!(
                    stderr.contains(word),
                    "its stderr doesn't say {word:?}:\n{stderr}"
                );
            }
        }
    }
}

/// Unset means auto: GLES on the first render node where there is one (the
/// GPU test machine), pixman where there is none (CI).
#[test]
fn by_default_the_screen_uses_the_gpu_when_there_is_one_and_software_when_not() {
    let env = Env::new();
    let mut screen = Screen::start(&env, "s", &[]).up();
    let report = report_in(&screen.stderr())
        .unwrap_or_else(|| panic!("no renderer line on stderr:\n{}", screen.stderr()));
    if gpu_expected() {
        let first = render_nodes()
            .first()
            .map(|n| n.display().to_string())
            .unwrap_or_else(|| panic!("HC_REQUIRE_GPU=1, but there is no /dev/dri/renderD*"));
        assert_eq!(screen.renderer(), "gles", "{report}");
        assert_eq!(
            report,
            format!("hypr-computer-screen: renderer gles on {first}")
        );
    } else {
        assert_eq!(screen.renderer(), "pixman", "{report}");
        assert!(
            report.starts_with("hypr-computer-screen: renderer pixman ("),
            "{report}"
        );
    }
    shows_the_app(&env, &mut screen, "the default renderer");
}

// The GPU path: these run where there is a render node, or HC_REQUIRE_GPU=1.
// Each forces gles, which can't fall back, so a broken GPU path fails them.

#[test]
fn on_the_gpu_forced_gles_reports_gles_and_shows_the_exact_colours() {
    if !gpu_leg("on_the_gpu_forced_gles_reports_gles_and_shows_the_exact_colours") {
        return;
    }
    let env = Env::new();
    let mut screen = Screen::start(&env, "s", &[(RENDERER, path("gles"))]).up();
    assert_eq!(screen.renderer(), "gles");
    let report = report_in(&screen.stderr()).unwrap_or_default();
    assert!(
        report.starts_with("hypr-computer-screen: renderer gles on /"),
        "{report:?}"
    );
    shows_the_app(&env, &mut screen, "gles");
}

/// Through the daemon, as an agent sees it: upright, exact, and redrawn when
/// another app comes to the front (a kept GPU target redraws only damage).
#[test]
fn on_the_gpu_an_agents_screenshots_are_upright_with_the_apps_exact_colours() {
    if !gpu_leg("on_the_gpu_an_agents_screenshots_are_upright_with_the_apps_exact_colours") {
        return;
    }
    let env = Env::new();
    let daemon = daemon_with(&env, &[(RENDERER, path("gles"))]);
    let mut shim = agent(&env);

    let _first = App::paint(&env, 1, RED, BLUE);
    assert_halves(&shim.screenshot(), RED, BLUE, "the first app, on gles");
    let _second = App::paint(&env, 1, BLUE, RED);
    assert_halves(&shim.screenshot(), BLUE, RED, "the second app, on gles");
    let log = daemon.log();
    let report = report_in(&log).unwrap_or_else(|| panic!("no renderer line in:\n{log}"));
    assert!(
        report.starts_with("hypr-computer-screen: renderer gles on /"),
        "{report}"
    );
}

const FIRST: Quadrants = [
    [0xd0, 0x20, 0x20],
    [0x20, 0xb0, 0x30],
    [0x20, 0x40, 0xd0],
    [0xe0, 0xc0, 0x20],
];
const SECOND: Quadrants = [
    [0x20, 0xc0, 0xc0],
    [0x90, 0x30, 0xa0],
    [0xf0, 0xf0, 0xf0],
    [0x60, 0x30, 0x10],
];

#[test]
fn on_the_gpu_the_live_view_shows_the_agents_screen_and_follows_it() {
    if !gpu_leg("on_the_gpu_the_live_view_shows_the_agents_screen_and_follows_it") {
        return;
    }
    let desk = Desktop::new();
    let mut cmd = desk.command(&support::daemon_bin());
    cmd.env(RENDERER, "gles");
    let daemon = support::Daemon::spawn(&desk.env, cmd, "daemon.log");
    let mut agent = desk.agent("gpu-agent");
    let _app = Probe::paint(&desk.screen(1), FIRST, "agent.app");
    let address = desk.wait_for_views(1, &daemon).remove(0).address.unwrap();

    desk.hypr.user_shows_workspace(VIEWS_WORKSPACE);
    wait_until_view_shows(&desk, &mut agent, &address, Duration::from_secs(1))
        .unwrap_or_else(|e| panic!("on first look: {e}\n{}", desk.report(&daemon)));
    let _next = Probe::paint(&desk.screen(1), SECOND, "agent.app");
    let shot = agent.screenshot();
    assert_eq!(shot.pixel(100, 100), SECOND[0], "the screenshot, top left");
    assert_eq!(
        shot.pixel(1180, 700),
        SECOND[3],
        "the screenshot, bottom right"
    );
    wait_until_view_shows(&desk, &mut agent, &address, Duration::from_secs(1))
        .unwrap_or_else(|e| panic!("after the screen changed: {e}\n{}", desk.report(&daemon)));
    let log = daemon.log();
    let report = report_in(&log).unwrap_or_else(|| panic!("no renderer line in:\n{log}"));
    assert!(
        report.starts_with("hypr-computer-screen: renderer gles on /"),
        "{report}"
    );
}
