//! Apps on the agent's screen use Wayland: the screen has no X server, so
//! every program `launch_app` starts is told to use Wayland, whatever the
//! daemon's own environment holds. Written from the spec alone.
//!
//! Against a build without the change, `every_wayland_variable_is_set` and
//! `the_daemons_own_x11_choices_are_replaced` fail (the variables aren't
//! set, and the daemon's values are passed through); the agent's-own-choice
//! and DISPLAY/WAYLAND_DISPLAY guards pass.
//!
//! The tests that need foot pass with a SKIPPED note where it isn't
//! installed.
#![forbid(unsafe_code)]

#[path = "../spec25/mod.rs"]
mod spec25;

use std::collections::HashMap;
use std::fs;

use serde_json::json;
use spec25::{Daemon, Env, Shim, TIMEOUT, installed, read_pids, wait_until};

const WAYLAND: [(&str, &str); 7] = [
    ("XDG_SESSION_TYPE", "wayland"),
    ("GDK_BACKEND", "wayland"),
    ("QT_QPA_PLATFORM", "wayland"),
    ("SDL_VIDEODRIVER", "wayland"),
    ("CLUTTER_BACKEND", "wayland"),
    ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
    ("MOZ_ENABLE_WAYLAND", "1"),
];

fn foot_or_skip() -> bool {
    let ok = installed("foot");
    if !ok {
        eprintln!("SKIPPED: foot isn't installed on this machine");
    }
    ok
}

/// A wrapper that writes its environment to `appenv`, then becomes foot.
fn foot_wrapper(env: &Env) -> std::path::PathBuf {
    env.script(
        "app.sh",
        &format!(
            "echo $$ >> '{pids}'\nenv > '{envf}'\nexec foot sh -c 'sleep 1000'",
            pids = env.path("pids").display(),
            envf = env.path("appenv").display(),
        ),
    )
}

/// The environment the wrapper recorded.
fn app_env(env: &Env) -> HashMap<String, String> {
    read_pids(&env.path("pids"), 1);
    let mut vars = HashMap::new();
    wait_until(TIMEOUT, || {
        let text = fs::read_to_string(env.path("appenv")).unwrap_or_default();
        vars = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        vars.contains_key("PATH")
    });
    vars
}

fn assert_wayland(vars: &HashMap<String, String>) {
    for (name, value) in WAYLAND {
        assert_eq!(
            vars.get(name).map(String::as_str),
            Some(value),
            "{name} in the app's environment"
        );
    }
}

#[test]
fn every_wayland_variable_is_set() {
    if !foot_or_skip() {
        return;
    }
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::ready(&env);
    shim.ok("launch_app", json!({"app": foot_wrapper(&env)}));
    assert_wayland(&app_env(&env));
}

#[test]
fn the_daemons_own_x11_choices_are_replaced() {
    if !foot_or_skip() {
        return;
    }
    let env = Env::new();
    let mut cmd = env.command(&spec25::bin("hypr-computer-daemon"));
    cmd.env("GDK_BACKEND", "x11")
        .env("XDG_SESSION_TYPE", "tty")
        .env("QT_QPA_PLATFORM", "xcb");
    let _daemon = Daemon::spawn(&env, cmd);
    let mut shim = Shim::ready(&env);
    shim.ok("launch_app", json!({"app": foot_wrapper(&env)}));
    assert_wayland(&app_env(&env));
}

#[test]
fn an_agents_own_choice_through_env_wins() {
    if !foot_or_skip() {
        return;
    }
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::ready(&env);
    let script = foot_wrapper(&env);
    shim.ok(
        "launch_app",
        json!({"app": "env", "args": ["GDK_BACKEND=x11", script]}),
    );
    let vars = app_env(&env);
    assert_eq!(vars.get("GDK_BACKEND").map(String::as_str), Some("x11"));
}

#[test]
fn display_stays_absent_and_wayland_display_stays_set() {
    if !foot_or_skip() {
        return;
    }
    let env = Env::new();
    let mut cmd = env.command(&spec25::bin("hypr-computer-daemon"));
    cmd.env("DISPLAY", ":77");
    let _daemon = Daemon::spawn(&env, cmd);
    let mut shim = Shim::ready(&env);
    shim.ok("launch_app", json!({"app": foot_wrapper(&env)}));
    let vars = app_env(&env);
    assert!(
        !vars.contains_key("DISPLAY"),
        "DISPLAY: {:?}",
        vars.get("DISPLAY")
    );
    assert!(
        vars.get("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()),
        "WAYLAND_DISPLAY missing"
    );
}
