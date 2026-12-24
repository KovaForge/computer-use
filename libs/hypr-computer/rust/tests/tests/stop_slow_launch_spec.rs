//! #140 (#39's safety rules): a stop ends a `launch_app` waiting for its
//! app's window, and an `open_url` waiting for the browser, with "Stopped by
//! the user", at once. Once resumed the agent goes on. Uses #31's helpers
//! (spec31/) for a daemon with a stand-in browser; the input calls' cases,
//! on #28's helpers, are in stop_slow_tools_spec.
//!
//! The interface these tests assume is #28's (spec28/mod.rs): "A call in
//! progress when the stop comes ends the same way [as a refused one]": a
//! failed tool call saying "Stopped by the user" and to ask the user.
#![forbid(unsafe_code)]

#[path = "../spec31/mod.rs"]
mod spec31;

use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How soon a call in progress must end once the user runs `hypr-computer
/// stop`: at once, not when the call would have ended anyway (for a window,
/// 10 s).
const AT_ONCE: Duration = Duration::from_millis(1500);

/// Whether a call has started its program.
type Begun<'a> = Box<dyn Fn() -> bool + 'a>;

/// #28's "stopped" reply (spec28's `Reply::is_stopped`).
fn assert_stopped(reply: &spec31::Reply, what: &str) {
    let text = reply.text();
    assert!(
        reply.raw.get("error").is_none()
            && reply.raw["result"]["isError"] == json!(true)
            && text.contains("Stopped by the user")
            && text.to_lowercase().contains("ask the user"),
        "{what}: a stopped agent's call must fail with \"Stopped by the user\" and tell it to \
         ask the user; it got {}",
        reply.raw
    );
}

/// `launch_app` waits for the app's window (up to 10 s), and `open_url`
/// for the browser. A stop meanwhile ends either at once.
#[test]
fn a_launch_or_open_url_waiting_for_a_window_ends_stopped_at_once() {
    let mut fake = None;
    let mut world = spec31::World::with_browser(|env| {
        let browser = env.fake_browser();
        let path = browser.path.clone();
        fake = Some(browser);
        path
    });
    let fake = fake.unwrap();
    let env = &world.env;
    // An app that starts and never opens a window.
    let started = env.path("windowless.started");
    let windowless = env.script(
        "windowless",
        &format!(
            "touch {}\nexec sleep 600",
            spec31::quote(&started.to_string_lossy())
        ),
    );
    let calls: Vec<(&str, Value, Begun)> = vec![
        (
            "launch_app",
            json!({"app": windowless.display().to_string()}),
            Box::new(|| started.exists()),
        ),
        (
            "open_url",
            json!({"url": "http://127.0.0.1:9/page"}),
            Box::new(|| !fake.launches().is_empty()),
        ),
    ];
    let mut agent = world.agent("claude-code");

    for (tool, args, begun) in &calls {
        let what = format!("the {tool} {args} in progress when the user stopped");
        let call = agent.shim.begin(tool, args.clone());
        assert!(
            spec31::wait_until(spec31::TIMEOUT, begun),
            "{tool} {args} never started its program"
        );
        // Still waiting for a window that never comes.
        thread::sleep(Duration::from_millis(500));

        let stopped = Instant::now();
        world.user_runs(&["stop"]);

        let reply = agent.shim.finish(call, spec31::CALL_TIMEOUT);
        assert_stopped(&reply, &what);
        assert!(
            stopped.elapsed() < AT_ONCE,
            "{what} ended {:?} after the user ran `hypr-computer stop`: a stop ends a call at once",
            stopped.elapsed()
        );

        world.user_runs(&["resume"]);
        let shot = agent.shim.call("screenshot", json!({}));
        assert!(
            !shot.is_error(),
            "after resume the agent must be served: {}",
            shot.raw
        );
    }
}
