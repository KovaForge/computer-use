//! FORK PATCH: #5: `screenshot_after_actions` in the config.
#![forbid(unsafe_code)]

#[path = "../spec25/mod.rs"]
mod spec25;

use std::fs;

use serde_json::{Value, json};
use spec25::{Daemon, Env, Shim};

fn images(raw: &Value) -> usize {
    raw["result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["type"] == "image")
        .count()
}

fn configure(env: &Env, text: &str) {
    let config = env.path("home").join(".config/hypr-computer");
    fs::create_dir_all(&config).expect("config dir");
    fs::write(config.join("config.toml"), text).expect("config.toml");
}

#[test]
fn screenshot_after_actions_ends_the_agents_own_actions_with_one_screenshot() {
    let env = Env::new();
    configure(&env, "screenshot_after_actions = true\n");
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::ready(&env);

    let at = json!({"x": 400, "y": 300});
    let click = shim.ok("click", at);
    assert_eq!(images(&click.raw), 1, "{:?}", click.text());

    let off = shim.ok("click", json!({"x": 400, "y": 300, "screenshot": false}));
    assert_eq!(images(&off.raw), 0, "{:?}", off.text());

    let steps =
        json!([{"action": "click", "x": 400, "y": 300}, {"action": "click", "x": 400, "y": 300}]);
    let batch = shim.ok("batch", json!({ "steps": steps }));
    assert_eq!(
        images(&batch.raw),
        1,
        "one for the batch, none per step: {:?}",
        batch.text()
    );

    let listed = shim.request("tools/list", json!({}));
    let click = listed["result"]["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|t| t["name"] == "click"))
        .expect("click listed");
    assert_eq!(
        click["inputSchema"]["properties"]["screenshot"]["default"],
        json!(true),
        "{click}"
    );
}

#[test]
fn without_the_setting_an_action_takes_no_screenshot() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::ready(&env);

    let click = shim.ok("click", json!({"x": 400, "y": 300}));
    assert_eq!(images(&click.raw), 0, "{:?}", click.text());
}
