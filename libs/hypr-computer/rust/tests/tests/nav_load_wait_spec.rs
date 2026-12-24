//! nav-load-wait: when the agent's browser is the app in front and an input
//! action (click, key, type, scroll, drag; alone, as a `batch` step, or as a
//! replayed `run_workflow` step) makes its front tab start loading a new
//! document, the action returns only once that navigation's `load` has
//! fired, or once `open_url`'s time limit has passed, whichever is first;
//! then the usual settle. So the screenshot an action returns, and `batch`'s
//! closing one, show the new page. Input that starts no navigation returns
//! about as fast as before, and a load that never finishes still lets the
//! action return, not as an error. Written from the spec alone.
//!
//! The pages come from the test's own server (spec26's `web`); the second
//! page's server waits `SLOW` before it answers, longer than the screen's
//! settle waits for, and paints the whole page a colour of its own.
//!
//! The tests that need a browser pass with a SKIPPED note where no
//! Chromium-family browser is installed (or `HC_BROWSER=none`); on CI
//! (`CI=true`) they fail instead, as open_url_spec's do.
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spec26::web::Page;
use spec26::{Agent, BLUE, CYAN, GREEN, HEIGHT, Image, MAGENTA, ORANGE, RED, WIDTH, YELLOW, css};

/// How long the second page's server takes to answer: well past every
/// wait for a still screen there is (the screen's own after input, about a
/// second; `run_workflow`'s after each step, up to 3 s, which the browser's
/// loading animation keeps busy), so only a wait for the load shows it.
const SLOW: Duration = Duration::from_secs(6);
/// The most that input starting no navigation may take, screenshot left
/// out: before this ticket it takes a few hundred ms at most, and the spec
/// allows no fixed extra wait.
const QUICK: Duration = Duration::from_millis(900);

/// The centre of the agent's screen.
const MID: (u32, u32) = (WIDTH / 2, HEIGHT / 2);

/// The page the navigation lands on: all blue, served `SLOW` late.
fn slow_page() -> Page {
    Page::solid("Arrived", BLUE, "").delayed(SLOW)
}

/// A page that is one big link to `href`, all orange.
fn link_page(href: &str) -> Page {
    Page::html(format!(
        "<!doctype html><html><head><title>Start</title></head>\
         <body style=\"margin:0\">\
         <a href=\"{href}\" style=\"display:block;width:100vw;height:100vh;\
         background:{orange}\"></a></body></html>",
        orange = css(ORANGE),
    ))
}

/// A page that is one big search box in a GET form to `/found`, all
/// orange; the box is named `q`.
fn form_page(value: &str) -> Page {
    Page::html(format!(
        "<!doctype html><html><head><title>Search</title></head>\
         <body style=\"margin:0\"><form action=\"/found\" method=\"get\">\
         <input name=\"q\" value=\"{value}\" autocomplete=\"off\" \
         style=\"display:block;box-sizing:border-box;width:100vw;height:100vh;\
         border:0;outline:none;background:{orange};color:{orange};font-size:40px\">\
         </form></body></html>",
        orange = css(ORANGE),
    ))
}

/// The image in a reply, which must have one.
fn image(reply: &spec26::Reply) -> Image {
    Image::from_result(&reply.raw["result"])
}

/// Calls `tool` with `args`, which must work; returns it and how long it
/// took.
fn timed(a: &mut Agent, tool: &str, args: Value) -> (spec26::Reply, Duration) {
    let started = Instant::now();
    let reply = a.shim.ok(tool, args);
    (reply, started.elapsed())
}

/// Opens `path` and checks that its orange is on the screen.
fn open_orange(a: &mut Agent, path: &str) {
    a.shim.open(&a.web.url(path));
    let (shown, shot) = a
        .shim
        .screenshot_until(spec26::TIMEOUT, |s| s.shows(ORANGE));
    assert!(shown, "the start page {path} isn't on the screen: {shot:?}");
}

/// Fails unless `shot`, what `what` returned, shows the page navigated to.
#[track_caller]
fn assert_arrived(a: &Agent, what: &str, shot: &Image, took: Duration) {
    assert!(
        shot.shows(BLUE),
        "{what} returned (after {took:?}) before the page it navigated to had loaded: \
         its screenshot shows {shot:?}, not the new page (blue); orange is the old \
         page. The browser asked for {:?}",
        a.web.paths()
    );
}

#[test]
fn a_click_on_a_link_returns_with_the_new_page_on_screen() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/arrived"));
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    let (reply, took) = timed(
        &mut a,
        "click",
        json!({"x": MID.0, "y": MID.1, "screenshot": true}),
    );
    assert_arrived(&a, "click", &image(&reply), took);
}

#[test]
fn a_click_without_a_screenshot_still_waits_for_the_load() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/arrived"));
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    let (_, took) = timed(&mut a, "click", json!({"x": MID.0, "y": MID.1}));
    let returned = Instant::now();
    let asked = a.web.wait_for("/arrived");
    assert!(
        asked.answered <= returned,
        "click returned after {took:?}, before the server had even answered for the \
         page it navigated to"
    );
    // The very next look shows it.
    let shot = a.shim.screenshot();
    assert_arrived(&a, "click (then screenshot)", &shot, took);
}

#[test]
fn return_in_a_form_returns_with_the_result_page_on_screen() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/search", form_page("everest"));
    a.web.page("/found?q=everest", slow_page());
    open_orange(&mut a, "/search");
    // Into the box, then Return on its own, as an agent in a find bar does.
    a.shim.ok("click", json!({"x": MID.0, "y": MID.1}));

    let (reply, took) = timed(&mut a, "key", json!({"keys": "Return", "screenshot": true}));
    assert_arrived(&a, "key Return", &image(&reply), took);
    assert!(
        a.web.paths().iter().any(|p| p == "/found?q=everest"),
        "the form wasn't sent as expected; the browser asked for {:?}",
        a.web.paths()
    );
}

/// The case seen live: click the search box, type, press Return, all in one
/// batch; its closing screenshot must show the result.
#[test]
fn a_batch_that_submits_a_search_ends_with_the_result_page() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/search", form_page(""));
    a.web.page("/found?q=everest", slow_page());
    open_orange(&mut a, "/search");

    let (reply, took) = timed(
        &mut a,
        "batch",
        json!({"steps": [
            {"action": "click", "x": MID.0, "y": MID.1},
            {"action": "type", "text": "everest"},
            {"action": "key", "keys": "Return"},
        ]}),
    );
    assert_arrived(&a, "batch [click, type, key Return]", &image(&reply), took);
}

/// A link click in the middle of a batch: the steps after it act on the
/// new page, and the closing screenshot shows it.
#[test]
fn a_batch_step_that_navigates_is_waited_for_before_the_next_step() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/arrived"));
    // The new page turns yellow when a key is pressed on it.
    a.web.page(
        "/arrived",
        Page::solid(
            "Arrived",
            BLUE,
            &format!(
                "addEventListener('keydown', () => {{\
                   document.body.style.background = '{}';\
                 }});",
                css(YELLOW)
            ),
        )
        .delayed(SLOW),
    );
    open_orange(&mut a, "/start");

    let reply = a.shim.ok(
        "batch",
        json!({"steps": [
            {"action": "click", "x": MID.0, "y": MID.1},
            {"action": "key", "keys": "space"},
        ]}),
    );
    let shot = image(&reply);
    assert!(
        shot.shows(YELLOW),
        "the key after the link click should reach the new page (yellow); the batch \
         ended showing {shot:?} (orange: the old page; blue: the new page, but the key \
         went to the old one)"
    );
}

/// A page script that navigates on a wheel turn: scrolling starts the load.
#[test]
fn a_scroll_that_navigates_returns_with_the_new_page_on_screen() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page(
        "/start",
        Page::solid(
            "Start",
            ORANGE,
            "addEventListener('wheel', () => { location.href = '/arrived'; }, {once: true});",
        ),
    );
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    let (reply, took) = timed(
        &mut a,
        "scroll",
        json!({"x": MID.0, "y": MID.1, "screenshot": true}),
    );
    assert_arrived(&a, "scroll", &image(&reply), took);
}

/// A replayed click that navigates waits for the load too: `run_workflow`'s
/// closing screenshot shows the new page.
#[test]
fn a_replayed_click_that_navigates_ends_the_run_on_the_new_page() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/arrived"));
    a.web.page("/arrived", slow_page());
    let start = a.web.url("/start");

    // Done once by hand, and saved.
    open_orange(&mut a, "/start");
    a.shim.ok("click", json!({"x": MID.0, "y": MID.1}));
    let (shown, shot) = a.shim.screenshot_until(spec26::TIMEOUT, |s| s.shows(BLUE));
    assert!(
        shown,
        "the hand-made click never got to the new page: {shot:?}"
    );
    let saved = a.shim.call(
        "save_workflow",
        json!({"name": "go", "description": "Follow the link", "fixed": [start]}),
    );
    assert!(!saved.is_error(), "save_workflow failed: {}", saved.raw);

    // Off somewhere else, then the replay.
    a.web
        .page("/elsewhere", Page::solid("Elsewhere", MAGENTA, ""));
    a.shim.open(&a.web.url("/elsewhere"));
    let (reply, took) = timed(&mut a, "run_workflow", json!({"name": "go"}));
    assert_arrived(&a, "run_workflow", &image(&reply), took);
    assert_eq!(
        a.web.requests_for("/start").len(),
        2,
        "the replay should open the start page again; the browser asked for {:?}",
        a.web.paths()
    );
    assert_eq!(
        a.web.requests_for("/arrived").len(),
        2,
        "the replay's click should ask for the new page again; the browser asked for {:?}",
        a.web.paths()
    );
}

/// A load that never finishes: the page draws at once, but its image never
/// comes. The click still returns, not as an error, within about the time
/// `open_url` gives such a page.
#[test]
fn a_load_that_never_finishes_still_lets_the_action_return() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    let hanging = |title: &str| {
        Page::html(format!(
            "<!doctype html><html><head><title>{title}</title></head>\
             <body style=\"margin:0;height:100vh;background:{green}\">\
             <img src=\"/never.png\" width=\"1\" height=\"1\"></body></html>",
            green = css(GREEN),
        ))
    };
    a.web.page("/hang", hanging("Hang"));
    a.web.page("/hang2", hanging("Hang again"));
    a.web.page(
        "/never.png",
        Page::html("").delayed(Duration::from_secs(120)),
    );
    a.web.page("/start", link_page("/hang2"));

    // How long open_url gives such a page: its limit.
    let started = Instant::now();
    let opened = a.shim.call(
        "open_url",
        json!({"url": a.web.url("/hang"), "screenshot": false}),
    );
    let limit = started.elapsed();
    assert!(
        !opened.is_error(),
        "open_url of a page that never finishes loading failed: {}",
        opened.raw
    );

    open_orange(&mut a, "/start");
    let started = Instant::now();
    let reply = a
        .shim
        .call("click", json!({"x": MID.0, "y": MID.1, "screenshot": true}));
    let took = started.elapsed();
    assert!(
        !reply.is_error(),
        "a click whose page never finishes loading should still work: {}",
        reply.raw
    );
    assert!(
        took <= limit + Duration::from_secs(5),
        "the click waited {took:?} for a load that never finishes; open_url gives up \
         after {limit:?}"
    );
    let shot = image(&reply);
    assert!(
        shot.shows(GREEN),
        "the page drawn so far should be on the screen: {shot:?}"
    );
}

/// Typing in a field on a page starts no navigation, and takes no longer
/// than it did.
#[test]
fn typing_in_a_field_returns_without_a_wait() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/search", form_page(""));
    a.web.page("/found?q=", slow_page());
    open_orange(&mut a, "/search");
    a.shim.ok("click", json!({"x": MID.0, "y": MID.1}));

    for (tool, args) in [
        ("type", json!({"text": "mount everest"})),
        ("key", json!({"keys": "BackSpace"})),
        ("key", json!({"keys": "ctrl+a"})),
        ("click", json!({"x": MID.0, "y": MID.1})),
    ] {
        let (_, took) = timed(&mut a, tool, args.clone());
        assert!(
            took < QUICK,
            "{tool} {args} started no navigation but took {took:?}"
        );
    }
    assert!(
        a.web.paths().iter().all(|p| !p.starts_with("/found")),
        "nothing should have been submitted; the browser asked for {:?}",
        a.web.paths()
    );
    assert!(a.shim.screenshot().shows(ORANGE));
}

/// A link to an anchor on the same page moves within the document: no new
/// document, no wait.
#[test]
fn a_same_page_anchor_returns_without_a_wait() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page(
        "/long",
        Page::html(format!(
            "<!doctype html><html><head><title>Long</title></head>\
             <body style=\"margin:0\">\
             <a href=\"#below\" style=\"display:block;width:100vw;height:100vh;\
             background:{orange}\"></a>\
             <div style=\"height:100vh;background:{cyan}\"></div>\
             <div id=\"below\" style=\"height:100vh;background:{magenta}\"></div>\
             </body></html>",
            orange = css(ORANGE),
            cyan = css(CYAN),
            magenta = css(MAGENTA),
        )),
    );
    open_orange(&mut a, "/long");
    let asked = a.web.requests_for("/long").len();

    let (_, took) = timed(&mut a, "click", json!({"x": MID.0, "y": MID.1}));
    assert!(
        took < QUICK,
        "a click on a same-page #anchor started no new document but took {took:?}"
    );
    assert_eq!(
        a.web.requests_for("/long").len(),
        asked,
        "the anchor reloaded the page"
    );
    let (moved, shot) = a
        .shim
        .screenshot_until(spec26::TIMEOUT, |s| s.shows(MAGENTA));
    assert!(moved, "the anchor didn't move the page: {shot:?}");
}

/// With another app in front of the browser, input to it is not held up:
/// only the browser's navigations are waited for.
#[test]
fn input_to_an_app_that_is_not_the_browser_returns_without_a_wait() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    if !foot_installed() {
        eprintln!("SKIPPED: foot isn't installed on this machine");
        return;
    }
    a.web.page("/start", link_page("/arrived"));
    open_orange(&mut a, "/start");

    a.shim.ok(
        "launch_app",
        json!({"app": "foot", "args": ["sh", "-c", "cat > /dev/null"]}),
    );
    let (in_front, shot) = a
        .shim
        .screenshot_until(spec26::TIMEOUT, |s| s.share(ORANGE) < 0.5);
    assert!(
        in_front,
        "foot never came in front of the browser: {shot:?}"
    );

    for (tool, args) in [
        ("type", json!({"text": "hello"})),
        ("key", json!({"keys": "Return"})),
        ("click", json!({"x": MID.0, "y": MID.1})),
    ] {
        let (_, took) = timed(&mut a, tool, args.clone());
        assert!(
            took < QUICK,
            "{tool} {args} to foot took {took:?}: input to an app that isn't the \
             browser must not wait"
        );
    }
    assert!(
        a.web.requests_for("/arrived").is_empty(),
        "input to foot reached the browser"
    );
}

fn foot_installed() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join("foot").is_file()))
}

// ---- The fixes asked for in review (#216) ----

/// How much longer than `QUICK` input may take that starts a navigation
/// which ends at once without a document (a 204): the navigation's own
/// round trip, and the two frames to paint.
const ENDS_AT_ONCE: Duration = Duration::from_millis(1500);

/// A 204 to a link click: the navigation ends without a new document, so
/// the click returns about as fast as one that starts nothing, the page
/// unchanged. (A guard: passes on the first version of the code too.)
#[test]
fn a_link_answered_with_no_content_returns_at_once_on_the_same_page() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/nothing"));
    a.web
        .page("/nothing", Page::html("").status("204 No Content"));
    open_orange(&mut a, "/start");

    let (reply, took) = timed(
        &mut a,
        "click",
        json!({"x": MID.0, "y": MID.1, "screenshot": true}),
    );
    assert!(
        !a.web.requests_for("/nothing").is_empty(),
        "the link wasn't followed; the browser asked for {:?}",
        a.web.paths()
    );
    let shot = image(&reply);
    assert!(
        took < ENDS_AT_ONCE,
        "a click on a link answered 204 No Content took {took:?}: its navigation \
         ended at once"
    );
    assert!(
        shot.shows(ORANGE),
        "after a 204 the page stays as it was (orange): {shot:?}"
    );
}

/// A link to a page that redirects (302) to the slow page: the redirect is
/// the same navigation, and the click waits for the page it ends on. (A
/// guard: passes on the first version of the code too.)
#[test]
fn a_link_that_redirects_waits_for_the_page_it_ends_on() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/moved"));
    a.web.page(
        "/moved",
        Page::html("")
            .status("302 Found")
            .header("Location: /arrived"),
    );
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    let (reply, took) = timed(
        &mut a,
        "click",
        json!({"x": MID.0, "y": MID.1, "screenshot": true}),
    );
    assert_arrived(&a, "click on a redirecting link", &image(&reply), took);
    assert!(
        !a.web.requests_for("/moved").is_empty(),
        "the browser never asked for the redirecting page: {:?}",
        a.web.paths()
    );
}

/// The address bar: ctrl+l, the URL of the slow page typed in, then Return,
/// which returns with that page on the screen. (A guard: passes on the
/// first version of the code too.)
#[test]
fn return_in_the_address_bar_returns_with_the_page_on_screen() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/elsewhere"));
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    a.shim.ok("key", json!({"keys": "ctrl+l"}));
    a.shim.ok("type", json!({"text": a.web.url("/arrived")}));
    let (reply, took) = timed(&mut a, "key", json!({"keys": "Return", "screenshot": true}));
    assert_arrived(&a, "key Return in the address bar", &image(&reply), took);
}

/// A stop while a click waits for the slow page it started ends the click
/// within a second, "Stopped by the user", not when the page loads. (A
/// guard on the wait for `load`, which already looks for a stop; the fix
/// adds the round trips and the paint wait, which this can't time.)
#[test]
fn a_stop_while_waiting_for_a_load_ends_the_call_at_once() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/start", link_page("/arrived"));
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");
    let cli = cli();

    let started = Instant::now();
    let (reply, ended, asked) = thread::scope(|s| {
        let shim = &mut a.shim;
        let clicked = s.spawn(move || {
            let reply = shim.call("click", json!({"x": MID.0, "y": MID.1}));
            (reply, Instant::now())
        });
        // Well into the wait for the load: the screen settled long ago.
        thread::sleep(Duration::from_millis(2000));
        // `hypr-computer stop` returns only once the call has let go, so
        // the time is taken from before it starts.
        let asked = Instant::now();
        let ran = a
            .env
            .command(&cli)
            .arg("stop")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(ran.status.success(), "`hypr-computer stop` failed: {ran:?}");
        let (reply, ended) = clicked.join().unwrap();
        (reply, ended, asked)
    });
    let took = ended - started;
    let after_stop = ended.saturating_duration_since(asked);
    eprintln!("TIMING click took {took:?}, ended {after_stop:?} after the stop was asked for");
    let text = reply.text();
    assert!(
        reply.is_error() && text.contains("Stopped by the user"),
        "a click stopped while it waited for a load must answer \"Stopped by the \
         user\"; it got {}",
        reply.raw
    );
    assert!(
        after_stop < Duration::from_secs(1) && took < SLOW - Duration::from_secs(2),
        "the click ended {after_stop:?} after `hypr-computer stop` was run, {took:?} \
         after it began: a stop ends the wait for a load (of a page served after \
         {SLOW:?}) within a second"
    );
}

/// The page the agent keeps open in a private window, so the browser has a
/// window left when its normal tab goes; all `colour`, with `script`.
fn keep_private(a: &mut Agent, path: &str, colour: spec26::Rgb, script: &str) {
    a.web.page(path, Page::solid("Private", colour, script));
    a.shim.ok(
        "open_url",
        json!({"url": a.web.url(path), "private": true, "screenshot": false}),
    );
}

/// The tab a click is waiting on crashes (the test kills the browser's
/// renderers) 1 s in, while the slow page it asked for is still on its
/// way: the click returns well before that page would have loaded.
/// (Fails on the first version of the code, though not by waiting out the
/// load: the crash already ends the wait for it there, but the click then
/// spends the whole two-frame paint wait (2 s) on the crashed tab and
/// returns after about 3.2 s. A tab that has gone needs no paint wait.)
#[test]
fn a_tab_that_crashes_while_loading_ends_the_wait() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    keep_private(&mut a, "/private", MAGENTA, "");
    a.web.page("/start", link_page("/arrived"));
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    let (reply, took, killed) = thread::scope(|s| {
        let shim = &mut a.shim;
        let clicked = s.spawn(move || {
            let started = Instant::now();
            let reply = shim.call("click", json!({"x": MID.0, "y": MID.1}));
            (reply, started.elapsed())
        });
        thread::sleep(Duration::from_millis(1000));
        let renderers: Vec<u32> =
            spec26::procs::browser_procs(a.browser.mark(), &a.browser.launches())
                .into_iter()
                .map(|p| p.pid)
                .filter(|pid| spec26::procs::cmdline(*pid).contains("--type=renderer"))
                .collect();
        for pid in &renderers {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
        let (reply, took) = clicked.join().unwrap();
        (reply, took, renderers)
    });
    assert!(
        !killed.is_empty(),
        "found no renderer process to crash among {}",
        spec26::procs::describe(&a.browser_procs())
    );
    assert!(
        !reply.is_error(),
        "a click whose tab crashed should still work: {}",
        reply.raw
    );
    assert!(
        took < Duration::from_secs(3),
        "the click took {took:?}: its tab crashed 1 s in, which ends the wait for \
         its page (served after {SLOW:?})"
    );
}

/// The page the click is on starts loading the slow page, then closes its
/// own tab 1.5 s later, well into the wait for that load: the click returns
/// at once, with the agent's other (private) window on the screen. (A
/// guard: the first version of the code returns at once too, after about
/// 1.7 s.)
#[test]
fn a_tab_that_closes_while_loading_ends_the_wait() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    keep_private(&mut a, "/private", MAGENTA, "");
    a.web.page(
        "/start",
        Page::html(format!(
            "<!doctype html><html><head><title>Start</title></head>\
             <body style=\"margin:0\">\
             <div id=\"go\" style=\"width:100vw;height:100vh;background:{orange}\"></div>\
             <script>document.getElementById('go').onclick = () => {{\
               location.href = '/arrived';\
               setTimeout(() => window.close(), 1500);\
             }};</script></body></html>",
            orange = css(ORANGE),
        )),
    );
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    let (reply, took) = timed(
        &mut a,
        "click",
        json!({"x": MID.0, "y": MID.1, "screenshot": true}),
    );
    let shot = image(&reply);
    assert!(
        shot.shows(MAGENTA) && !shot.shows(ORANGE),
        "the page's tab should have closed, leaving the private window (magenta) \
         on the screen: {shot:?}"
    );
    assert!(
        took < Duration::from_secs(3),
        "the click took {took:?}: its tab closed 1.5 s in, which ends the wait for \
         its page (served after {SLOW:?})"
    );
}

/// While a click waits for the slow page it started in the agent's normal
/// tab, the agent's private tab goes to a page of its own that loads at
/// once. The click still waits for its own page. (Fails on the first
/// version of the code, which follows one navigation only, so the private
/// tab's replaces the click's and the click returns on the old page.)
#[test]
fn a_navigation_in_another_tab_does_not_end_the_wait() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    // The private page goes to /quick once /signal says "go".
    a.web.page("/signal", Page::html("wait"));
    a.web.page("/quick", Page::solid("Quick", RED, ""));
    keep_private(
        &mut a,
        "/private",
        MAGENTA,
        "setInterval(async () => {\
           const r = await fetch('/signal');\
           if ((await r.text()) === 'go') location.href = '/quick';\
         }, 100);",
    );
    a.web.page("/start", link_page("/arrived"));
    a.web.page("/arrived", slow_page());
    open_orange(&mut a, "/start");

    let (reply, took) = thread::scope(|s| {
        let shim = &mut a.shim;
        let clicked = s.spawn(move || {
            let started = Instant::now();
            let reply = shim.ok("click", json!({"x": MID.0, "y": MID.1, "screenshot": true}));
            (reply, started.elapsed())
        });
        thread::sleep(Duration::from_millis(1500));
        a.web.page("/signal", Page::html("go"));
        clicked.join().unwrap()
    });
    assert!(
        !a.web.requests_for("/quick").is_empty(),
        "the private tab never went to its own page; the browser asked for {:?}",
        a.web.paths()
    );
    assert_arrived(
        &a,
        "click (with a navigation in the other tab)",
        &image(&reply),
        took,
    );
}

/// The `hypr-computer` command, built once per test run next to the
/// daemon.
fn cli() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let daemon = spec26::bin("hypr-computer-daemon");
            let dir = daemon.parent().unwrap().to_path_buf();
            let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap();
            let status = Command::new(env!("CARGO"))
                .args(["build", "--quiet", "--bins", "-p", "cli"])
                .arg("--manifest-path")
                .arg(workspace.join("Cargo.toml"))
                .arg("--target-dir")
                .arg(dir.parent().unwrap())
                .status()
                .unwrap();
            assert!(status.success(), "building hypr-computer failed");
            dir.join("hypr-computer")
        })
        .clone()
}
