//! #140 (#39's safety rules): the website limit fails closed. If the
//! filtering proxy isn't answering, the agent's browser loads nothing: it
//! never falls back to a direct connection. And a page's WebSocket to an
//! unlisted host is refused like any other request of its own. Uses #32's
//! helpers (spec32/), with this machine's Chromium.
//!
//! The interface these tests assume is #32's (spec32/mod.rs). For the proxy
//! that isn't answering, the browser's own launcher (as a distribution's
//! wrapper might) points it at a port where nothing listens, in place of the
//! daemon's proxy: whatever the reason the proxy can't be reached, the
//! browser must not go around it.
//!
//! These need a Chromium-family browser. Without one they pass with a
//! SKIPPED note, except where `$CI` is set: there a missing browser fails.
#![forbid(unsafe_code)]

#[path = "../spec32/mod.rs"]
mod spec32;

use std::net::TcpListener;
use std::path::PathBuf;

use spec32::{
    Page, RealBrowser, Site, TEAL, TIMEOUT, Web, World, find_browser, give_it_time, quote,
    wait_until,
};

/// Whether to go on: this machine has a browser. Without one, a test
/// passes with a note, but fails under CI, which must run it.
fn browser_or_skip(found: bool) -> bool {
    if !found {
        assert!(
            std::env::var_os("CI").is_none(),
            "no Chromium-family browser on this CI machine: these tests must run there"
        );
        eprintln!("SKIPPED: no Chromium-family browser is installed on this machine");
    }
    found
}

/// A port on 127.0.0.1 where nothing listens.
fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[test]
fn with_the_proxy_not_answering_the_browser_loads_nothing() {
    let Some(real) = find_browser() else {
        browser_or_skip(false);
        return;
    };
    let dead = dead_port();
    let mut browser = None;
    let mut world = World::with_browser(|env| {
        // The launcher swaps the daemon's proxy for one that isn't there.
        let swap = env.script(
            "swap-proxy",
            &format!(
                "for a in \"$@\"; do\n\
                   shift\n\
                   case \"$a\" in\n\
                     --proxy-server=*) set -- \"$@\" --proxy-server=http://127.0.0.1:{dead} ;;\n\
                     *) set -- \"$@\" \"$a\" ;;\n\
                   esac\n\
                 done\n\
                 exec {real} \"$@\"",
                real = quote(&real.to_string_lossy()),
            ),
        );
        let b = RealBrowser::new(env, &swap);
        let path: PathBuf = b.path.clone();
        browser = Some(b);
        path
    });
    let browser = browser.unwrap();
    let mut agent = world.agent("alpha");
    let site = Site::start("127.0.0.2");
    site.page("/page", Page::solid("Page", TEAL, ""));

    let reply = agent
        .shim
        .call("open_url", serde_json::json!({"url": site.url("/page")}));
    assert!(
        browser.launches() > 0,
        "open_url never started the browser: {}",
        reply.raw
    );
    give_it_time();
    site.assert_untouched("with its proxy not answering, the browser");
    let shot = agent.shim.screenshot();
    assert!(
        shot.share(TEAL) < 0.1,
        "with its proxy not answering, the browser showed the page: {shot:?}"
    );
    drop(agent);
    drop(browser);
}

#[test]
fn a_websocket_to_an_unlisted_host_is_refused() {
    let mut w = Web::start();
    if !browser_or_skip(w.has_browser()) {
        return;
    }
    let other = w.unlisted.addr;
    w.listed.page(
        "/page",
        Page::solid(
            "Sockets",
            TEAL,
            &format!(
                "<script>\
                 for (const u of ['ws://{other}/ws', 'wss://{other}/wss']) {{\
                   try {{ const s = new WebSocket(u); s.onerror = () => {{}}; }} catch (e) {{}}\
                 }}</script>"
            ),
        ),
    );
    w.world.user_runs(&["allow", "--sites", "127.0.0.2"]);

    let reply = w.open(&w.listed.url("/page"));
    assert!(!reply.is_error(), "{}", reply.raw);
    assert!(w.screen_shows(TEAL), "the listed page never showed");
    assert!(
        wait_until(TIMEOUT, || w.listed.paths().iter().any(|p| p == "/page")),
        "the listed page was never asked for"
    );
    give_it_time();
    w.unlisted
        .assert_untouched("a listed page's WebSocket to an unlisted host");
}
