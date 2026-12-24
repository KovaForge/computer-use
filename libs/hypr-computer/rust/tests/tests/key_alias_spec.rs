//! FORK PATCH: #7: `key` as a spelling of `keys`.
#![forbid(unsafe_code)]

#[path = "../spec25/mod.rs"]
mod spec25;

use std::fs;

use serde_json::json;
use spec25::Agent;

#[test]
fn key_takes_key_for_keys_and_still_redacts_it() {
    let mut a = Agent::with_probe();
    a.shim.ok("key", json!({"key": "q"}));

    let log_dir = a.env.path("home").join(".local/state/hypr-computer/log");
    let mut logs = String::new();
    for entry in fs::read_dir(&log_dir).expect("log dir") {
        let path = entry.expect("entry").path();
        logs.push_str(&fs::read_to_string(path).expect("read log"));
    }
    assert!(logs.contains("\"tool\":\"key\""), "{logs}");
    assert!(!logs.contains("\"q\""), "a typed character leaked: {logs}");
}
