//! #140 (#39's safety rules): under an app limit, an app the user allowed
//! can't hand the agent another app. When an allowed app starts a different
//! program itself (not through `launch_app`: a terminal or a launcher
//! running one), that program's window, once in front, gets no input from
//! the agent: each input call is refused, naming it, and nothing reaches it.
//! Otherwise `allow foot` would allow everything foot can start. Uses #31's
//! helpers (spec31/).
//!
//! The interface these tests assume, refining spec31's "an app's windows are
//! those of the process `launch_app` started, and of its children": a
//! window's app is the app `launch_app` started when that process made it;
//! a window made by any other process (a child, or one started some other
//! way) is the app its own program is, by its file name, as `launch_app`
//! would name it. So a child running the same program as its parent is
//! still that app.
#![forbid(unsafe_code)]

#[path = "../spec31/mod.rs"]
mod spec31;

use std::thread;

use serde_json::Value;
use spec31::{
    BLUE, GREEN, ORANGE, PURPLE, QUIET, TIMEOUT, World, assert_refused, hex, input_calls, quote,
    wait_until,
};

const NOTES: (spec31::Rgb, spec31::Rgb) = (GREEN, BLUE);
const PAINT: (spec31::Rgb, spec31::Rgb) = (ORANGE, PURPLE);

#[test]
fn a_window_of_another_program_an_allowed_app_started_gets_no_input() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    world.user_runs(&["allow", "notes"]);

    let env = &world.env;
    let notes_bin = env.app_program("notes-bin");
    let paint = env.app_program("paint");
    let paint_log = spec31::Log {
        path: env.path("paint.log"),
    };
    let go = env.path("paint.go");
    // notes: once told to, it starts paint itself, as a terminal would.
    let notes = env.script(
        "notes",
        &format!(
            "( while [ ! -e {go} ]; do sleep 0.1; done; \
               exec {paint} --top {top} --bottom {bottom} --log {log} ) &\n\
             exec {notes_bin} \"$@\"",
            go = quote(&go.to_string_lossy()),
            paint = quote(&paint.to_string_lossy()),
            top = hex(PAINT.0),
            bottom = hex(PAINT.1),
            log = quote(&paint_log.path.to_string_lossy()),
            notes_bin = quote(&notes_bin.to_string_lossy()),
        ),
    );
    let (reply, notes_app) = agent.launch_program(env, &notes, "notes", NOTES, &[]);
    assert!(
        !reply.is_error(),
        "launch_app of notes, which the user allowed, failed: {}",
        reply.raw
    );
    assert!(
        notes_app
            .log
            .wait_for(|e| e.iter().any(|e| e["event"] == "ready"))
    );
    agent.click_reaches(&notes_app);

    std::fs::write(&go, "").unwrap();
    assert!(
        paint_log.wait_for(|e| e.iter().any(|e| e["event"] == "ready")),
        "notes never started paint: {:?}",
        paint_log.events()
    );
    let mut last = None;
    let in_front = wait_until(TIMEOUT, || {
        let shot = agent.shim.screenshot();
        let ok = shot.shows(PAINT);
        last = Some(shot);
        ok
    });
    assert!(in_front, "paint's window never came in front: {last:?}");

    let (notes_before, paint_before) = (notes_app.log.inputs().len(), paint_log.inputs().len());
    for (tool, args) in input_calls() {
        let reply = agent.shim.call(tool, args.clone());
        assert_refused(
            &reply,
            "paint",
            &format!(
                "{tool} {args} while paint, which allowed notes started but the user didn't \
                 allow, is in front"
            ),
        );
    }
    thread::sleep(QUIET);
    assert_eq!(
        paint_log.inputs()[paint_before..].to_vec(),
        Vec::<Value>::new(),
        "refused input reached paint"
    );
    assert_eq!(
        notes_app.log.inputs()[notes_before..].to_vec(),
        Vec::<Value>::new(),
        "refused input reached notes"
    );
}
