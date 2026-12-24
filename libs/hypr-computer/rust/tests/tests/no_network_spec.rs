//! #139 (story 39 of #39): the daemon and everything it runs are cut off
//! from the network, apart from what the agent's apps need. The website
//! proxy of #32 is the one way out, for the agent's browser, and listens on
//! 127.0.0.1 only. Written from the issue alone; spec139/ says what
//! interface it assumes and how the sockets are read.
#![forbid(unsafe_code)]

#[path = "../spec139/mod.rs"]
mod spec139;

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use serde_json::json;
use spec139::{
    BLUE, Daemon, Env, GREEN, Held, Outside, Page, Proxied, QUIET, Shim, Site, TIMEOUT, Watch, Web,
    World, arguments, daemon_pid, give_it_time, held, is_proxy_listener, network_ip, port_of,
    screens, wait_until,
};

#[track_caller]
fn assert_none(bad: &[Held], what: &str) {
    assert!(
        bad.is_empty(),
        "{what}: the daemon or a screen held inet sockets other than the proxy's \
         (pid, program, socket): {bad:#?}"
    );
}

/// With agents at work, the only inet socket of the daemon and its screens
/// is the proxy's listener on 127.0.0.1; a screen holds none.
#[test]
fn only_the_proxy_listens_and_only_on_loopback() {
    let mut p = Proxied::start();
    let port = port_of(&p.proxy);
    let mut beta = p.world.agent("beta");
    beta.launch(&p.world.env, "notes", (GREEN, BLUE));
    let daemon = daemon_pid(&p.world.env);

    let screens = screens(daemon);
    assert_eq!(
        screens.len(),
        2,
        "two agents are working, so two screens should be running under the daemon"
    );
    let held = held(daemon);
    let listeners: Vec<&Held> = held
        .iter()
        .filter(|h| is_proxy_listener(&h.sock, port))
        .collect();
    assert_eq!(
        listeners.len(),
        1,
        "the proxy should listen on 127.0.0.1:{port}, once: {held:#?}"
    );
    let others: Vec<Held> = held
        .iter()
        .filter(|h| !is_proxy_listener(&h.sock, port))
        .cloned()
        .collect();
    assert_none(&others, "with two agents working");
    assert!(
        held.iter().all(|h| !screens.contains(&h.pid)),
        "a screen holds an inet socket: {held:#?}"
    );
}

/// Whatever tools the agents call and whatever the user runs, the daemon
/// and its screens open no inet socket: no connection, no lookup, no other
/// listener. (`open_url` is the browser's way out, through the proxy; see
/// the tests below.)
#[test]
fn no_tool_and_no_command_opens_a_network_socket() {
    let mut p = Proxied::start();
    let port = port_of(&p.proxy);
    let daemon = daemon_pid(&p.world.env);
    let watch = Watch::start(daemon, move |h| is_proxy_listener(&h.sock, port));

    let mut beta = p.world.agent("beta");
    beta.launch(&p.world.env, "notes", (GREEN, BLUE));
    let tools = beta.shim.tools();
    assert!(!tools.is_empty(), "tools/list gave no tools");
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or_default().to_owned();
        if name == "open_url" {
            continue;
        }
        let args = arguments(&p.world.env, &name, &tool["inputSchema"]);
        // Whatever it answers: only the sockets matter here.
        let _ = beta.shim.call(&name, args);
    }
    for args in [
        &["allow", "--list"][..],
        &["stop"],
        &["resume"],
        &["stop", "beta"],
        &["resume", "beta"],
        &["allow", "notes", "--sites", "example.com"],
        &["allow", "--off"],
    ] {
        let _ = p.world.hypr_computer(args);
    }
    // A third agent comes and goes: its screen starts and is torn down.
    {
        let gamma = p.world.agent("gamma");
        drop(gamma);
    }
    let _ = beta.shim.screenshot();
    std::thread::sleep(QUIET);

    assert_none(&watch.finish(), "while agents used every tool but open_url");
}

/// `open_url` leaves the fetching to the browser: the daemon neither
/// connects to the page's host nor opens any socket for it. The browser
/// here is a fake that never fetches, so nothing may reach the site at all.
#[test]
fn open_url_leaves_the_fetching_to_the_browser() {
    let outside = Outside::start();
    let mut fake = None;
    let mut world = World::with_browser(|env| {
        let browser = env.fake_browser();
        let path = browser.path.clone();
        fake = Some(browser);
        path
    });
    let fake = fake.unwrap();
    let daemon = daemon_pid(&world.env);
    // The proxy's port isn't known before the browser starts: any one
    // listener on 127.0.0.1 is let through here, and checked after.
    let watch = Watch::start(daemon, |h| {
        h.sock.is_listener() && h.sock.local.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST)
    });
    let mut agent = world.agent("alpha");
    let url = format!("http://{}/page", outside.addr);
    // Not waited for: the fake never shows the page.
    agent.shim.begin("open_url", json!({ "url": url }));
    assert!(
        wait_until(TIMEOUT, || !fake.launches().is_empty()),
        "open_url never started the browser"
    );
    give_it_time();

    assert_eq!(
        outside.connections(),
        Vec::new(),
        "open_url of {url} with a browser that fetches nothing: the page's host \
         was reached anyway, so the daemon connected to it itself"
    );
    assert_none(&watch.finish(), "during open_url");
    let proxy = spec139::proxy_of(&fake.args().remove(0)).expect("no --proxy-server");
    let listeners: Vec<Held> = held(daemon)
        .into_iter()
        .filter(|h| h.sock.is_listener())
        .collect();
    assert!(
        listeners.len() == 1 && is_proxy_listener(&listeners[0].sock, port_of(&proxy)),
        "the one listener must be the proxy the browser was given ({proxy}): {listeners:#?}"
    );
}

/// With a real browser, a page on the network is reached only through the
/// proxy. While it loads, the only inet sockets of the daemon and its
/// programs are the proxy's: its listener; connections accepted on it; and
/// connections out (TCP, or a name lookup on port 53) held by the process
/// that holds the listener. A screen holds none. (The browser's own sockets
/// are the app's. Which site each outgoing connection serves can't be told
/// from outside, and Chromium asks the proxy for sites of its own, such as
/// Google's, so any TCP connection the proxy's process holds is let
/// through; allowed_sites_spec checks that only allowed sites are reached.)
#[test]
fn a_page_on_the_network_goes_out_only_through_the_proxy() {
    let mut web = Web::start();
    if !web.has_browser() {
        return;
    }
    let site = Site::start(&network_ip().to_string());
    site.page("/warm", Page::solid("warm", BLUE, ""));
    site.page("/page", Page::solid("page", GREEN, ""));
    // The browser starts with the first page, so the proxy is known after.
    let warm = web.open(&site.url("/warm"));
    assert!(
        !warm.is_error(),
        "open_url of the first page failed: {}",
        warm.raw
    );
    let port = port_of(&web.proxy());
    let daemon = daemon_pid(&web.world.env);
    let now = held(daemon);
    let proxy_pid = now
        .iter()
        .find(|h| is_proxy_listener(&h.sock, port))
        .unwrap_or_else(|| {
            panic!("no process of the daemon's listens on 127.0.0.1:{port}: {now:#?}")
        })
        .pid;
    let watch = Watch::start(daemon, move |h| {
        let s = &h.sock;
        is_proxy_listener(s, port)
            || (s.is_tcp() && s.local.port() == port && s.local.ip().is_loopback())
            || (h.pid == proxy_pid && s.is_tcp() && !s.is_listener())
            || (h.pid == proxy_pid && s.table.starts_with("udp") && s.remote.port() == 53)
    });

    let reply = web.open(&site.url("/page"));
    assert!(
        !reply.is_error(),
        "open_url of the page failed: {}",
        reply.raw
    );
    assert!(
        site.wait_for("/page"),
        "the page's site never got the request"
    );
    assert!(web.screen_shows(GREEN), "the page never showed");
    for _ in 0..3 {
        web.agent.shim.screenshot();
    }

    assert_none(&watch.finish(), "while a page on the network loaded");
}

/// A bus address on the network doesn't take the daemon there: with
/// `DBUS_SESSION_BUS_ADDRESS=tcp:...` pointing at this machine's own
/// non-loopback address, an agent works and nothing connects to it.
#[test]
fn a_bus_on_the_network_is_never_used() {
    let outside = Outside::start();
    let env = Env::new();
    let bus = match outside.addr.ip() {
        IpAddr::V4(ip) => format!("tcp:host={ip},port={},family=ipv4", outside.addr.port()),
        IpAddr::V6(ip) => format!("tcp:host={ip},port={},family=ipv6", outside.addr.port()),
    };
    let daemon = Daemon::start_with(&env, &[("DBUS_SESSION_BUS_ADDRESS", Path::new(&bus))]);
    let mut shim = Shim::start(&env, "alpha");
    // The agent works: its screen starts and answers.
    shim.screenshot();
    let _ = shim.call("move", json!({"x": 10, "y": 10}));
    give_it_time();
    shim.screenshot();

    assert_eq!(
        outside.connections(),
        Vec::new(),
        "the daemon connected to the D-Bus address {bus}, which is on the network"
    );
    drop(shim);
    drop(daemon);
}
