//! Accessibility tools (`controls`, `read_screen`, `press_control`) and
//! isolated per-screen D-Bus (AT-SPI + FileChooser portal).
#![forbid(unsafe_code)]

#[path = "../support/mod.rs"]
mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use support::app::{self, Log};
use support::{Daemon, Env, agent, text};

const RED: [u8; 3] = [0xd0, 0x20, 0x20];
const BLUE: [u8; 3] = [0x20, 0x40, 0xd0];

fn has_dbus_daemon() -> bool {
    Command::new("dbus-daemon")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn accessibility_tools_are_listed_with_expected_read_only_hints() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = agent(&env);
    let reply = shim.request("tools/list", json!({}));
    let tools = reply["result"]["tools"].as_array().unwrap();
    let find = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    };
    assert_eq!(find("controls")["annotations"]["readOnlyHint"], json!(true));
    assert_eq!(
        find("read_screen")["annotations"]["readOnlyHint"],
        json!(true)
    );
    assert_eq!(
        find("press_control")["annotations"]["readOnlyHint"],
        json!(false)
    );
}

#[test]
fn accessibility_tools_degrade_cleanly_for_apps_without_atspi() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = agent(&env);
    let log = Log::new(&env);

    let launched = shim.call(
        "launch_app",
        json!({"app": app::program(), "args": app::args(RED, BLUE, &log)}),
    );
    assert_eq!(launched["isError"], false, "{launched}");

    let controls = shim.call("controls", json!({}));
    assert_eq!(controls["isError"], false, "{controls}");
    assert!(
        text(&controls).contains("screenshot"),
        "expected screenshot hint: {controls}"
    );

    let read = shim.call("read_screen", json!({}));
    assert_eq!(read["isError"], false, "{read}");
    assert!(
        text(&read).contains("screenshot"),
        "expected screenshot hint: {read}"
    );

    let press = shim.call("press_control", json!({"name": "Save"}));
    assert_eq!(press["isError"], true, "{press}");
}

#[test]
fn screen_starts_isolated_bus_and_a11y_without_leaking_dbus_env() {
    if !has_dbus_daemon() {
        eprintln!("SKIPPED: dbus-daemon isn't installed");
        return;
    }
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = agent(&env);
    let log = Log::new(&env);

    let launched = shim.call(
        "launch_app",
        json!({"app": app::program(), "args": app::args(RED, BLUE, &log)}),
    );
    assert_eq!(launched["isError"], false, "{launched}");

    let ready = log.wait_for("ready");
    assert_eq!(
        ready["bus"],
        json!(null),
        "DBUS_SESSION_BUS_ADDRESS must stay unset"
    );
    let runtime = Path::new(ready["runtime_dir"].as_str().unwrap());
    assert!(
        runtime.join("bus").exists(),
        "isolated session bus socket missing at {}",
        runtime.join("bus").display()
    );
    assert!(
        runtime.join("a11y-bus").exists(),
        "isolated AT-SPI bus socket missing at {}",
        runtime.join("a11y-bus").display()
    );

    // Portal config, when xdg-desktop-portal is installed, must restrict to FileChooser only.
    let screen_dir = runtime.parent().unwrap();
    let portals_conf = screen_dir.join("portal-config/xdg-desktop-portal/portals.conf");
    if portals_conf.exists() {
        let conf = fs::read_to_string(&portals_conf).unwrap();
        assert!(conf.contains("default=none"), "{conf}");
        assert!(
            conf.contains("org.freedesktop.impl.portal.FileChooser="),
            "{conf}"
        );
    }
}

#[test]
fn press_control_redacts_text_in_the_action_log() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = agent(&env);
    let log = Log::new(&env);
    let _ = shim.call(
        "launch_app",
        json!({"app": app::program(), "args": app::args(RED, BLUE, &log)}),
    );

    let secret = "super-secret-value-123";
    let _ = shim.call(
        "press_control",
        json!({"name": "Search", "text": secret, "enter": true}),
    );

    let log_dir = env.path("home").join(".local/state/hypr-computer/log");
    let entries: Vec<String> = fs::read_dir(&log_dir)
        .unwrap()
        .filter_map(|e| fs::read_to_string(e.ok()?.path()).ok())
        .collect();
    let combined = entries.join("\n");
    assert!(
        !combined.contains(secret),
        "press_control leaked `text` into the action log: {combined}"
    );
    let logged_press = combined
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["tool"] == "press_control")
        .expect("press_control call logged");
    assert_eq!(
        logged_press["arguments"]["text"],
        json!({"characters": secret.len()}),
        "{logged_press}"
    );

    // Unknown/misspelled keys are redacted too so secrets never leak to disk.
    let typo_secret = "never-log-this-typo-secret";
    let _ = shim.call("press_control", json!({"id": 1, "value": typo_secret}));
    let entries: Vec<String> = fs::read_dir(&log_dir)
        .unwrap()
        .filter_map(|e| fs::read_to_string(e.ok()?.path()).ok())
        .collect();
    let combined = entries.join("\n");
    assert!(
        !combined.contains(typo_secret),
        "press_control leaked unknown key into the action log: {combined}"
    );
}

#[test]
fn press_control_requires_id_or_name() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = agent(&env);

    let reply = shim.call("press_control", json!({}));
    assert_eq!(
        reply["isError"],
        json!(true),
        "missing id and name must fail cleanly: {reply}"
    );
}
