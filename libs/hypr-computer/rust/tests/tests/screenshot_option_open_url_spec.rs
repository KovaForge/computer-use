//! #178 (178-1): `open_url` takes the optional boolean `screenshot` too: true
//! adds an image of the screen once the page has loaded. A refused or failed
//! open gets none. Written from the spec alone; spec178/ says what interface
//! it assumes. The tests that need a browser pass with a SKIPPED note where
//! none is installed (and fail on CI), as open_url_spec's do.
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use serde_json::{Value, json};
use spec26::web::Page;
use spec26::{Agent, GREEN, RED};

fn images(raw: &Value) -> usize {
    raw["result"]["content"]
        .as_array()
        .map_or(0, |c| c.iter().filter(|b| b["type"] == "image").count())
}

#[test]
fn open_url_with_screenshot_true_returns_the_loaded_page() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page(
        "/p",
        Page::html(format!(
            "<!doctype html><html><head><title>P</title></head>\
             <body style=\"margin:0;height:100vh;background:{red}\">\
             <script>addEventListener('load', () => {{\
               document.body.style.background = '{green}';\
             }});</script></body></html>",
            red = spec26::css(RED),
            green = spec26::css(GREEN),
        )),
    );
    // 178-4: no image only when it says `screenshot: false`.
    let plain = a.shim.call(
        "open_url",
        json!({"url": a.web.url("/p"), "screenshot": false}),
    );
    assert!(!plain.is_error(), "{}", plain.raw);
    assert_eq!(images(&plain.raw), 0, "no image when false: {}", plain.raw);

    let reply = a.shim.call(
        "open_url",
        json!({"url": a.web.url("/p"), "screenshot": true}),
    );
    assert!(!reply.is_error(), "{}", reply.raw);
    assert_eq!(images(&reply.raw), 1, "{}", reply.raw);
    let shot = spec26::Image::from_result(&reply.raw["result"]);
    assert!(
        shot.shows(GREEN),
        "the image must show the loaded page (green), not the page still loading: {shot:?}"
    );
}

#[test]
fn a_refused_or_bad_open_gets_no_screenshot() {
    let mut a = Agent::start();
    a.shim.assert_has_open_url();
    for url in ["ftp://127.0.0.1/", "file:///etc/passwd", "not a url"] {
        let reply = a
            .shim
            .call("open_url", json!({"url": url, "screenshot": true}));
        assert!(reply.is_error(), "{url}: {}", reply.raw);
        assert_eq!(images(&reply.raw), 0, "{url}: {}", reply.raw);
    }
    let reply = a.shim.call(
        "open_url",
        json!({"url": "http://127.0.0.1:9/", "screenshot": "yes"}),
    );
    assert!(reply.is_error(), "{}", reply.raw);
    assert!(
        reply.text().contains("screenshot"),
        "names `screenshot`: {}",
        reply.raw
    );
    assert_eq!(images(&reply.raw), 0);
}
