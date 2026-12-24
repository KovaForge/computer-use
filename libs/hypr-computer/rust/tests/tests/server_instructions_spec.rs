//! #178 (178-3): the server tells the agent how to use it, in the MCP
//! `instructions` of its server info, as v0.8's did: few calls, pixel
//! coordinates, `screenshot: true` on an action, a `batch` for known next
//! actions. It must reach the agent both ways a client opens a session: the
//! `initialize` handshake, and `server/discover` of MCP 2026-07-28, which
//! Claude Code 2.1 speaks (it sends no `initialize`). Only facts are tested,
//! not the wording. Written from the spec alone; spec178/ says what
//! interface it assumes.
#![forbid(unsafe_code)]

#[path = "../spec178/mod.rs"]
mod spec178;
#[path = "../support/mod.rs"]
mod support;

use serde_json::{Value, json};
use spec178::instruction_gaps;
use support::{Daemon, Env, Shim};

/// What a client on MCP 2026-07-28 sends in place of an `initialize`: its
/// `_meta`, on every request.
fn inline_meta() -> Value {
    json!({ "_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "claude-code", "version": "2.1"},
    }})
}

/// The `instructions` of `result`, which must have some.
#[track_caller]
fn instructions(result: &Value, how: &str) -> String {
    match result["instructions"].as_str() {
        Some(text) if !text.trim().is_empty() => text.to_owned(),
        _ => panic!("{how}: the result has no instructions: {result}"),
    }
}

#[track_caller]
fn assert_says_the_facts(text: &str, how: &str) {
    let gaps = instruction_gaps(text);
    assert!(
        gaps.is_empty(),
        "{how}: the instructions leave out {gaps:?}: {text}"
    );
}

#[test]
fn initialize_carries_instructions_with_the_facts() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::start(&env);
    let result = shim.initialize();

    assert_says_the_facts(&instructions(&result, "initialize"), "initialize");
}

#[test]
fn server_discover_carries_instructions_with_the_facts() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::start(&env);
    // No `initialize` first, as Claude Code 2.1 does it.
    let reply = shim.request("server/discover", inline_meta());
    assert!(reply.get("error").is_none(), "server/discover: {reply}");

    assert_says_the_facts(
        &instructions(&reply["result"], "server/discover"),
        "server/discover",
    );
}

#[test]
fn both_ways_give_the_same_instructions() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut handshake = Shim::start(&env);
    let init = instructions(&handshake.initialize(), "initialize");
    let mut inline = Shim::start(&env);
    let reply = inline.request("server/discover", inline_meta());
    let discovered = instructions(&reply["result"], "server/discover");

    assert_eq!(init, discovered, "one text, whichever way the client asks");
}

#[test]
fn a_client_that_never_discovers_still_has_its_tools() {
    // Claude Code 2.1 may go straight to tools/list: the instructions don't
    // get in the way of that (and the server info is as it was).
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::start(&env);
    let tools = shim.request("tools/list", inline_meta());
    assert!(tools.get("error").is_none(), "{tools}");
    assert!(
        tools["result"]["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|t| t["name"] == "batch")),
        "{tools}"
    );

    let mut other = Shim::start(&env);
    let result = other.initialize();
    assert_eq!(result["serverInfo"]["name"], "hypr-computer", "{result}");
    assert!(result["capabilities"]["tools"].is_object(), "{result}");
}
