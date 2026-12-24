//! FORK PATCH: #4: `launch_app` optional `env` (validated, values redacted
//! from the action log) and a clearer `scroll` negative-amount error hint.
#![forbid(unsafe_code)]

#[path = "../spec25/mod.rs"]
mod spec25;

use std::fs;
use std::path::PathBuf;

use serde_json::json;
use spec25::{Agent, Daemon, Env, Shim, wait_for_file};

fn dump_env_script(env: &Env, out: &std::path::Path) -> PathBuf {
    env.script(
        "dump_env.sh",
        &format!("env > '{}'\nexit 0\n", out.display()),
    )
}

#[test]
fn launch_app_passes_custom_env_and_redacts_values_from_action_log() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::ready(&env);
    let dumped = env.path("dumped.env");
    let script = dump_env_script(&env, &dumped);
    let secret = "super-secret-env-value-9f8e7d";

    shim.ok(
        "launch_app",
        json!({
            "app": script,
            "env": {
                "RUST_LOG": "debug",
                "SHAREX_PROFILE_STARTUP": "1",
                "CUSTOM_SECRET_TOKEN": secret,
            },
        }),
    );

    let contents = fs::read_to_string(&dumped).expect("dumped env");
    assert!(
        contents.lines().any(|l| l == "RUST_LOG=debug"),
        "{contents}"
    );
    assert!(
        contents.lines().any(|l| l == "SHAREX_PROFILE_STARTUP=1"),
        "{contents}"
    );
    assert!(
        contents
            .lines()
            .any(|l| l == format!("CUSTOM_SECRET_TOKEN={secret}")),
        "{contents}"
    );

    let log_dir = env.path("home").join(".local/state/hypr-computer/log");
    let mut logs = String::new();
    for entry in fs::read_dir(&log_dir).expect("log dir") {
        let path = entry.expect("entry").path();
        logs.push_str(&fs::read_to_string(path).expect("read log"));
    }
    assert!(
        logs.contains("CUSTOM_SECRET_TOKEN") && logs.contains("RUST_LOG"),
        "expected env keys in action log: {logs}"
    );
    assert!(
        !logs.contains(secret),
        "secret env value must never appear in action log: {logs}"
    );
    assert!(
        !logs.contains("SHAREX_PROFILE_STARTUP=1") && !logs.contains("\"debug\""),
        "env values must never appear in action log: {logs}"
    );
}

#[test]
fn launch_app_rejects_reserved_and_invalid_env_entries() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::ready(&env);
    let script = dump_env_script(&env, &env.path("never.env"));

    for name in [
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "DBUS_SESSION_BUS_ADDRESS",
        "DISPLAY",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "LD_AUDIT",
        "LD_DYNAMIC_WEAK",
        "LD_DEBUG",
        "LD_ORIGIN_PATH",
        "PATH",
        "HYPR_COMPUTER_SCREEN",
        "HYPR_COMPUTER_CUSTOM",
        "http_proxy",
    ] {
        let reply = shim.call(
            "launch_app",
            json!({"app": script, "env": {name: "override"}}),
        );
        assert!(reply.is_error(), "{name} must be rejected: {:?}", reply.raw);
        let text = reply.text();
        assert!(
            text.contains("reserved"),
            "{name} error should say reserved: {text}"
        );
    }

    for bad_name in ["", "1ABC", "A-B", "A=B", "A B"] {
        let reply = shim.call(
            "launch_app",
            json!({"app": script, "env": {bad_name: "value"}}),
        );
        assert!(
            reply.is_error(),
            "{bad_name:?} must be rejected: {:?}",
            reply.raw
        );
    }

    let non_string = shim.call("launch_app", json!({"app": script, "env": {"FOO": 42}}));
    assert!(non_string.is_error(), "{:?}", non_string.raw);

    let non_object = shim.call("launch_app", json!({"app": script, "env": ["FOO=bar"]}));
    assert!(non_object.is_error(), "{:?}", non_object.raw);
}

#[test]
fn launch_app_gives_an_app_a_throwaway_home() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::ready(&env);
    let out = env.path("home.txt");
    let script = env.script(
        "home.sh",
        &format!("printf %s \"$HOME\" > '{}'\nexit 0\n", out.display()),
    );
    let throwaway = env.path("throwaway").display().to_string();

    shim.ok(
        "launch_app",
        json!({"app": script, "env": {"HOME": throwaway}}),
    );
    assert_eq!(wait_for_file(&out, &throwaway), throwaway);

    let relative = shim.call(
        "launch_app",
        json!({"app": script, "env": {"XDG_DATA_HOME": "data"}}),
    );
    assert!(relative.is_error(), "{:?}", relative.raw);
    assert!(relative.text().contains("absolute"), "{}", relative.text());
}

/// The daemon has the user's real XDG directories, as systemd's user
/// environment often does, and apps prefer them to HOME.
#[test]
fn a_throwaway_home_does_not_keep_the_users_xdg_directories() {
    const DIRS: [&str; 4] = [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ];
    let env = Env::new();
    let real = env.path("home");
    let mut cmd = env.command(&spec25::bin("hypr-computer-daemon"));
    for name in DIRS {
        cmd.env(name, real.join(name));
    }
    let _daemon = Daemon::spawn(&env, cmd);
    let mut shim = Shim::ready(&env);
    let throwaway = env.path("throwaway").display().to_string();
    let data = env.path("data").display().to_string();
    let mut dump = |file: &str, vars: serde_json::Value| {
        let out = env.path(file);
        let script = env.script(
            &format!("{file}.sh"),
            &format!("env > '{}'\nexit 0\n", out.display()),
        );
        shim.ok("launch_app", json!({"app": script, "env": vars}));
        fs::read_to_string(&out).expect("dumped env")
    };
    let has = |text: &str, line: String| text.lines().any(|l| l == line);

    let only_home = dump("only_home", json!({"HOME": throwaway}));
    assert!(has(&only_home, format!("HOME={throwaway}")), "{only_home}");
    for name in DIRS {
        assert!(!only_home.contains(&format!("{name}=")), "{only_home}");
    }

    let with_data = dump(
        "with_data",
        json!({"HOME": throwaway, "XDG_DATA_HOME": data}),
    );
    assert!(
        has(&with_data, format!("XDG_DATA_HOME={data}")),
        "{with_data}"
    );
    assert!(!with_data.contains("XDG_CONFIG_HOME="), "{with_data}");

    // Without a throwaway HOME, an app keeps the user's directories.
    let usual = dump("usual", json!({"RUST_LOG": "debug"}));
    for name in DIRS {
        let line = format!("{name}={}", real.join(name).display());
        assert!(has(&usual, line), "{usual}");
    }
}

#[test]
fn scroll_negative_amount_returns_direction_hint() {
    let mut a = Agent::with_probe();
    for bad in [-5, 0] {
        let reply = a
            .shim
            .call("scroll", json!({"x": 400, "y": 300, "amount": bad}));
        assert!(reply.is_error(), "amount {bad} must fail: {:?}", reply.raw);
        let text = reply.text();
        assert!(
            text.contains("direction")
                && text.contains("up")
                && text.contains("down")
                && text.contains("left")
                && text.contains("right")
                && text.contains("positive"),
            "missing scroll hint for {bad}: {text}"
        );
    }
}
