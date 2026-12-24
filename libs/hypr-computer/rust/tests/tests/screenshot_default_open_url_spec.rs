//! #178 (178-4): `open_url` shows the page by default: `screenshot` absent
//! or null gives an image of the loaded page, `false` none, a refused open
//! none. The batch's and the other tools' are in screenshot_default_spec.
//! Written from the spec alone; spec178/ says what interface it assumes. The
//! tests that need a browser pass with a SKIPPED note where none is
//! installed (and fail on CI), as open_url_spec's do.
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use serde_json::{Value, json};
use spec26::web::Page;
use spec26::{GREEN, RED};

fn images(raw: &Value) -> usize {
    raw["result"]["content"]
        .as_array()
        .map_or(0, |c| c.iter().filter(|b| b["type"] == "image").count())
}

fn with(mut args: Value, shot: Value) -> Value {
    args["screenshot"] = shot;
    args
}

/// A page that is red until it has loaded, then green.
fn loading_page() -> Page {
    Page::html(format!(
        "<!doctype html><html><head><title>P</title></head>\
         <body style=\"margin:0;height:100vh;background:{red}\">\
         <script>addEventListener('load', () => {{\
           document.body.style.background = '{green}';\
         }});</script></body></html>",
        red = spec26::css(RED),
        green = spec26::css(GREEN),
    ))
}

#[test]
fn open_url_without_screenshot_returns_the_loaded_page() {
    for absent in [None, Some(Value::Null)] {
        let mut a = spec26::Agent::start();
        if !a.has_browser() {
            return;
        }
        a.web.page("/p", loading_page());
        let args = match absent {
            None => json!({"url": a.web.url("/p")}),
            Some(null) => with(json!({"url": a.web.url("/p")}), null),
        };
        let reply = a.shim.call("open_url", args);
        assert!(!reply.is_error(), "{}", reply.raw);
        assert_eq!(images(&reply.raw), 1, "an image by default: {}", reply.raw);
        let shot = spec26::Image::from_result(&reply.raw["result"]);
        assert!(
            shot.shows(GREEN),
            "the image shows the loaded page (green), not one still loading: {shot:?}"
        );
    }
}

#[test]
fn open_url_with_screenshot_false_has_no_image() {
    let mut a = spec26::Agent::start();
    if !a.has_browser() {
        return;
    }
    a.web.page("/p", loading_page());
    let reply = a.shim.call(
        "open_url",
        json!({"url": a.web.url("/p"), "screenshot": false}),
    );
    assert!(!reply.is_error(), "{}", reply.raw);
    assert_eq!(images(&reply.raw), 0, "{}", reply.raw);
}

#[test]
fn a_refused_or_failed_open_url_has_no_image_even_by_default() {
    let mut a = spec26::Agent::start();
    a.shim.assert_has_open_url();
    for url in ["ftp://127.0.0.1/", "file:///etc/passwd", "not a url"] {
        let reply = a.shim.call("open_url", json!({ "url": url }));
        assert!(reply.is_error(), "{url}: {}", reply.raw);
        assert_eq!(images(&reply.raw), 0, "{url}: {}", reply.raw);
    }
    // The page can't load: nothing listens on port 9 (if there's a browser;
    // if not, the call fails for that).
    let reply = a
        .shim
        .call("open_url", json!({"url": "http://127.0.0.1:9/"}));
    if reply.is_error() {
        assert_eq!(images(&reply.raw), 0, "{}", reply.raw);
        assert!(!reply.text().is_empty());
    }
}
