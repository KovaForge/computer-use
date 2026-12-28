//! Browser tab control (`tabs`, `tab`, `open_url(new_tab)`):
//! - In-process `tools::Registry` contract tests (schemas, readOnlyHint,
//!   URL/query redaction, `new_tab` plumbing, argument validation, read-only &
//!   app limits, action-log redaction).
//! - Real Chromium + daemon + shim E2E tests (opening new tabs, `target="_blank"`,
//!   listing tabs in stable 1-based order, switching without reload, closing
//!   tabs, private-window tab tracking, URL secret redaction, and site limits
//!   with `new_tab: true`).
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain::limits::{Action as LimitAction, Refusal as LimitRefusal};
use ports::{
    Action, AppCommand, BoxFuture, BrowserTab, Launched, OpenedPage, Png, Screen, ScreenError,
    TabSelector, WebPage,
};
use serde_json::{Map, Value, json};
use spec26::web::Page;
use spec26::{Agent, BLUE, GREEN, Image, ORANGE, YELLOW};
use tools::{Admit, Call, CallError, Content, Registry, ToolOutput};

fn obj(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn texts(out: &ToolOutput) -> Vec<String> {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.clone()),
            Content::Image(_) => None,
        })
        .collect()
}

fn images(out: &ToolOutput) -> usize {
    out.content
        .iter()
        .filter(|c| matches!(c, Content::Image(_)))
        .count()
}

#[derive(Default)]
struct FakeState {
    opened: Vec<(String, bool, bool)>,
    tabs: Vec<BrowserTab>,
    switched: Vec<(TabSelector, bool)>,
    fail_switch: Option<String>,
    front_app: Option<String>,
}

struct FakeTabScreen {
    state: Arc<Mutex<FakeState>>,
}

impl FakeTabScreen {
    fn new(tabs: Vec<BrowserTab>) -> (Arc<Self>, Arc<Mutex<FakeState>>) {
        let state = Arc::new(Mutex::new(FakeState {
            tabs,
            ..FakeState::default()
        }));
        (
            Arc::new(Self {
                state: state.clone(),
            }),
            state,
        )
    }
}

impl Screen for FakeTabScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(vec![0x89, b'P', b'N', b'G'])) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }

    fn open_page(&self, page: WebPage) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        let state = self.state.clone();
        Box::pin(async move {
            state
                .lock()
                .unwrap()
                .opened
                .push((page.url.clone(), page.private, page.new_tab));
            Ok(OpenedPage {
                url: page.url,
                title: "Opened".to_owned(),
                loaded: true,
            })
        })
    }

    fn front_app(&self) -> BoxFuture<'_, Option<String>> {
        let state = self.state.clone();
        Box::pin(async move { state.lock().unwrap().front_app.clone() })
    }

    fn tabs(&self) -> BoxFuture<'_, Result<Vec<BrowserTab>, ScreenError>> {
        let state = self.state.clone();
        Box::pin(async move { Ok(state.lock().unwrap().tabs.clone()) })
    }

    fn switch_tab(
        &self,
        selector: TabSelector,
        close: bool,
    ) -> BoxFuture<'_, Result<BrowserTab, ScreenError>> {
        let state = self.state.clone();
        Box::pin(async move {
            let mut guard = state.lock().unwrap();
            guard.switched.push((selector.clone(), close));
            if let Some(why) = &guard.fail_switch {
                return Err(ScreenError(why.clone()));
            }
            let pos = match &selector {
                TabSelector::Id(id) => guard.tabs.iter().position(|t| t.id == *id),
                TabSelector::Match(q) => {
                    let q = q.to_ascii_lowercase();
                    guard.tabs.iter().position(|t| {
                        t.title.to_ascii_lowercase().contains(&q)
                            || t.url.to_ascii_lowercase().contains(&q)
                    })
                }
            };
            let Some(idx) = pos else {
                return Err(ScreenError("no matching tab".to_owned()));
            };
            if close {
                Ok(guard.tabs.remove(idx))
            } else {
                for (i, t) in guard.tabs.iter_mut().enumerate() {
                    t.active = i == idx;
                }
                Ok(guard.tabs[idx].clone())
            }
        })
    }
}

type LoggedCall = (String, Option<Map<String, Value>>);

struct FakeAdmit {
    screen: Arc<dyn Screen>,
    read_only: bool,
    logged: Arc<Mutex<Vec<LoggedCall>>>,
}

impl FakeAdmit {
    fn new(screen: Arc<dyn Screen>) -> Self {
        Self {
            screen,
            read_only: false,
            logged: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn read_only(screen: Arc<dyn Screen>) -> Self {
        Self {
            screen,
            read_only: true,
            logged: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl Admit for FakeAdmit {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = self.screen.clone();
        Box::pin(async move { Ok(screen) })
    }

    fn allows(&self, action: LimitAction<'_>) -> Result<(), LimitRefusal> {
        if self.read_only && !matches!(action, LimitAction::Look) {
            return Err(LimitRefusal::ReadOnly);
        }
        if let LimitAction::Open { host } = action
            && host == "blocked.example"
        {
            return Err(LimitRefusal::Site {
                host: host.to_owned(),
            });
        }
        Ok(())
    }

    fn log(&self, call: &Call<'_>) {
        self.logged
            .lock()
            .unwrap()
            .push((call.tool.to_owned(), call.arguments.clone()));
    }
}

// ============================================================================
// In-process `tools::Registry` contract tests
// ============================================================================

#[test]
fn tools_registry_lists_tabs_and_tab_before_batch_with_expected_schemas() {
    let reg = Registry::builtin();
    let specs = reg.list();
    let names: Vec<&str> = specs.iter().map(|s| s.name).collect();
    assert_eq!(names.last(), Some(&"batch"), "batch must remain last");
    assert!(names.contains(&"tabs"), "{names:?}");
    assert!(names.contains(&"tab"), "{names:?}");
    assert!(!names.contains(&"switch_tab"), "{names:?}");
    assert!(reg.only_reads("tabs"), "tabs must be readOnlyHint: true");
    assert!(!reg.only_reads("tab"), "tab must be readOnlyHint: false");

    let open_url = specs.iter().find(|s| s.name == "open_url").unwrap();
    let new_tab = &open_url.input_schema["properties"]["new_tab"];
    assert_eq!(new_tab["type"], "boolean", "{open_url:?}");
    assert_eq!(new_tab["default"], json!(false), "{open_url:?}");

    let tab = specs.iter().find(|s| s.name == "tab").unwrap();
    assert!(
        tab.description.to_ascii_lowercase().contains("screenshot"),
        "tab description must mention screenshot: {}",
        tab.description
    );
    assert_eq!(
        tab.input_schema["properties"]["screenshot"]["default"],
        json!(false)
    );
    assert_eq!(
        tab.input_schema["properties"]["action"]["enum"],
        json!(["switch", "close"])
    );
    assert_eq!(
        tab.input_schema["properties"]["action"]["default"],
        json!("switch")
    );
    assert!(
        tab.input_schema["properties"].get("close").is_none(),
        "deprecated `close` bool must not be in schema: {:?}",
        tab.input_schema
    );
    assert_eq!(tab.input_schema["properties"]["id"]["minimum"], json!(1));
}

#[tokio::test]
async fn open_url_forwards_new_tab_flag_and_rejects_non_boolean() {
    let (screen, state) = FakeTabScreen::new(Vec::new());
    let session = FakeAdmit::new(screen);
    let reg = Registry::builtin();

    let out = reg
        .call(
            &session,
            "open_url",
            obj(json!({"url": "https://example.com/a", "screenshot": false})),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    let out = reg
        .call(
            &session,
            "open_url",
            obj(json!({
                "url": "https://example.com/b",
                "new_tab": true,
                "private": true,
                "screenshot": false
            })),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");

    let opened = state.lock().unwrap().opened.clone();
    assert_eq!(
        opened,
        vec![
            ("https://example.com/a".to_owned(), false, false),
            ("https://example.com/b".to_owned(), true, true),
        ]
    );

    let err = reg
        .call(
            &session,
            "open_url",
            obj(json!({"url": "https://example.com/c", "new_tab": "yes"})),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::InvalidArguments(_)), "{err:?}");

    // Site allowlist still blocks `open_url(new_tab: true)`.
    let blocked = reg
        .call(
            &session,
            "open_url",
            obj(json!({"url": "https://blocked.example/page", "new_tab": true, "screenshot": false})),
        )
        .await
        .unwrap();
    assert!(blocked.is_error, "{blocked:?}");
    assert_eq!(
        state.lock().unwrap().opened.len(),
        2,
        "blocked site must not reach screen even with new_tab: true"
    );
}

#[tokio::test]
async fn tabs_formats_active_private_empty_and_redacts_url_secrets() {
    let (empty_screen, _) = FakeTabScreen::new(Vec::new());
    let empty_session = FakeAdmit::new(empty_screen);
    let reg = Registry::builtin();

    let empty = reg.call(&empty_session, "tabs", Map::new()).await.unwrap();
    assert!(!empty.is_error, "{empty:?}");
    assert!(
        texts(&empty)
            .join(" ")
            .to_lowercase()
            .contains("no browser"),
        "{empty:?}"
    );

    let (screen, _) = FakeTabScreen::new(vec![
        BrowserTab {
            id: 1,
            title: "Docs".to_owned(),
            url: "https://alice:topsecret@example.com/docs?q=tabs&access_token=tok999#id_token=jwt123".to_owned(),
            active: false,
            private: false,
        },
        BrowserTab {
            id: 2,
            title: "Private Vault".to_owned(),
            url: "https://example.com/@ada/profile?page=2&api_key=k123#section-1".to_owned(),
            active: true,
            private: true,
        },
    ]);
    let session = FakeAdmit::new(screen);
    let out = reg.call(&session, "tabs", Map::new()).await.unwrap();
    assert!(!out.is_error, "{out:?}");
    let body = texts(&out).join("\n");
    assert!(!body.contains("topsecret"), "userinfo leaked: {body}");
    assert!(!body.contains("alice:"), "username leaked: {body}");
    assert!(!body.contains("tok999"), "access_token leaked: {body}");
    assert!(!body.contains("jwt123"), "id_token fragment leaked: {body}");
    assert!(!body.contains("k123"), "api_key leaked: {body}");
    assert!(
        body.contains("[1] \"Docs\" https://example.com/docs?q=tabs&access_token=[REDACTED]#id_token=[REDACTED]"),
        "{body}"
    );
    assert!(
        body.contains("[2] [active] \"Private Vault\" https://example.com/@ada/profile?page=2&api_key=[REDACTED]#section-1 (private)"),
        "{body}"
    );
}

#[tokio::test]
async fn tab_handles_id_match_action_screenshot_validation_and_limits() {
    let (screen, state) = FakeTabScreen::new(vec![
        BrowserTab {
            id: 1,
            title: "Home".to_owned(),
            url: "https://example.com/home".to_owned(),
            active: false,
            private: false,
        },
        BrowserTab {
            id: 2,
            title: "Settings".to_owned(),
            url: "https://user:pw@example.com/settings?token=sec".to_owned(),
            active: true,
            private: true,
        },
    ]);
    let session = FakeAdmit::new(screen.clone());
    let reg = Registry::builtin();

    // Switch by id (default action: "switch") with screenshot: true.
    let out = reg
        .call(&session, "tab", obj(json!({"id": 1, "screenshot": true})))
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(images(&out), 1, "{out:?}");
    assert!(
        texts(&out)
            .join(" ")
            .contains("Switched to tab [1] \"Home\" https://example.com/home"),
        "{out:?}"
    );

    // Explicit action: "switch" also works.
    let out = reg
        .call(&session, "tab", obj(json!({"id": 1, "action": "switch"})))
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(images(&out), 0, "{out:?}");

    // Close by match (default screenshot: false) and verify URL redaction.
    let out = reg
        .call(
            &session,
            "tab",
            obj(json!({"match": "settings", "action": "close"})),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(images(&out), 0, "{out:?}");
    let body = texts(&out).join(" ");
    assert!(!body.contains("pw") && !body.contains("sec"), "{body}");
    assert!(
        body.contains(
            "Closed tab [2] \"Settings\" https://example.com/settings?token=[REDACTED] (private)"
        ),
        "{body}"
    );

    // Missing both id and match -> clear tool error (not JSON-RPC error).
    for missing_args in [json!({}), json!({"action": "close"})] {
        let missing = reg
            .call(&session, "tab", obj(missing_args.clone()))
            .await
            .unwrap();
        assert!(
            missing.is_error,
            "expected error for {missing_args}: {missing:?}"
        );
        let msg = texts(&missing).join(" ").to_lowercase();
        assert!(msg.contains("id") && msg.contains("match"), "{msg}");
    }

    // Invalid arguments -> CallError::InvalidArguments.
    for bad in [
        json!({"id": 0}),
        json!({"id": "1"}),
        json!({"match": ""}),
        json!({"match": "   "}),
        json!({"match": 42}),
        json!({"id": 1, "match": "Home"}),
        json!({"id": 1, "action": "reload"}),
        json!({"id": 1, "action": ""}),
        json!({"id": 1, "action": true}),
        json!({"id": 1, "action": 123}),
        json!({"id": 1, "screenshot": "yes"}),
    ] {
        let err = reg
            .call(&session, "tab", obj(bad.clone()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, CallError::InvalidArguments(_)),
            "expected InvalidArguments for {bad}, got {err:?}"
        );
    }

    // Logged arguments keep valid action, redact URL secrets in `match`, and
    // redact invalid action / unknown keys.
    let _ = reg
        .call(
            &session,
            "tab",
            obj(json!({
                "match": "https://u:p@host/x?token=secret99",
                "action": "close",
                "extra": "typo-secret"
            })),
        )
        .await;
    {
        let logs = session.logged.lock().unwrap();
        let (_, last_args) = logs.last().unwrap();
        let last_args = last_args.as_ref().unwrap();
        assert!(
            !last_args
                .get("match")
                .unwrap()
                .to_string()
                .contains("secret99"),
            "{last_args:?}"
        );
        assert!(
            !last_args.get("match").unwrap().to_string().contains("u:p@"),
            "{last_args:?}"
        );
        assert_eq!(
            last_args.get("action"),
            Some(&json!("close")),
            "{last_args:?}"
        );
        assert_eq!(
            last_args.get("extra"),
            Some(&json!({"characters": "typo-secret".len()})),
            "{last_args:?}"
        );
    }
    let _ = reg
        .call(
            &session,
            "tab",
            obj(json!({"id": 1, "action": "secret-typo"})),
        )
        .await;
    {
        let logs = session.logged.lock().unwrap();
        let (_, last_args) = logs.last().unwrap();
        let last_args = last_args.as_ref().unwrap();
        assert_eq!(
            last_args.get("action"),
            Some(&json!({"characters": "secret-typo".len()})),
            "invalid action must be redacted in log: {last_args:?}"
        );
    }

    // Read-only mode allows `tabs` and refuses `tab`.
    let ro = FakeAdmit::read_only(screen);
    let ro_tabs = reg.call(&ro, "tabs", Map::new()).await.unwrap();
    assert!(!ro_tabs.is_error, "{ro_tabs:?}");
    let ro_tab = reg.call(&ro, "tab", obj(json!({"id": 1}))).await.unwrap();
    assert!(ro_tab.is_error, "{ro_tab:?}");
    let ro_text = texts(&ro_tab).join(" ").to_lowercase();
    assert!(ro_text.contains("read-only"), "{ro_text}");
    assert_eq!(
        state.lock().unwrap().switched.len(),
        4,
        "refused tab call must not reach screen"
    );
}

// ============================================================================
// Real Chromium + daemon + shim end-to-end tests
// ============================================================================

#[test]
fn tabs_and_tab_behave_cleanly_before_any_browser_starts() {
    let mut a = Agent::start();

    let list = a.shim.call("tabs", json!({}));
    assert!(
        !list.is_error(),
        "tabs before open_url failed: {}",
        list.raw
    );
    assert!(
        list.text().to_lowercase().contains("no browser"),
        "expected clean empty-tabs message: {}",
        list.text()
    );

    let sw = a.shim.call("tab", json!({"id": 1}));
    assert!(
        sw.is_error(),
        "tab before browser starts must fail cleanly: {}",
        sw.raw
    );
    assert!(
        sw.text().to_lowercase().contains("browser"),
        "{}",
        sw.text()
    );
}

#[test]
fn open_url_new_tab_target_blank_list_switch_without_reload_and_close() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/a",
        Page::html(format!(
            "<!doctype html><html><head><title>Page Alpha</title></head>\
             <body style=\"margin:0;height:100vh;background:{orange}\">\
             <h1>Alpha Marker</h1>\
             <button id=\"bump\" onclick=\"this.dataset.n=(+(this.dataset.n||0)+1);this.textContent='Count '+this.dataset.n\">Count 0</button>\
             </body></html>",
            orange = spec26::css(ORANGE),
        )),
    );
    a.web.page(
        "/b",
        Page::html(format!(
            "<!doctype html><html><head><title>Page Beta</title></head>\
             <body style=\"margin:0;height:100vh;background:{blue}\">\
             <h1>Beta Marker</h1>\
             <a href=\"/c\" target=\"_blank\" rel=\"noopener\">Open Gamma Tab</a>\
             </body></html>",
            blue = spec26::css(BLUE),
        )),
    );
    a.web.page(
        "/c",
        Page::html(format!(
            "<!doctype html><html><head><title>Page Gamma</title></head>\
             <body style=\"margin:0;height:100vh;background:{green}\">\
             <h1>Gamma Marker</h1>\
             </body></html>",
            green = spec26::css(GREEN),
        )),
    );

    // Tab 1: Page Alpha; mutate DOM state so we can prove switching back does not reload.
    a.shim.ok(
        "open_url",
        json!({"url": a.web.url("/a"), "screenshot": false}),
    );
    a.shim.ok("press_control", json!({"name": "Count 0"}));
    let alpha_before = a.shim.ok("read_screen", json!({})).text();
    assert!(alpha_before.contains("Count 1"), "{alpha_before}");

    // Tab 2: Page Beta opened in a new tab (preserves Page Alpha).
    a.shim.ok(
        "open_url",
        json!({"url": a.web.url("/b"), "new_tab": true, "screenshot": false}),
    );
    assert!(
        a.shim.screenshot().shows(BLUE),
        "new_tab Page Beta should be in front"
    );

    // Tab 3: Page Gamma opened via target="_blank" link from Page Beta.
    a.shim
        .ok("press_control", json!({"name": "Open Gamma Tab"}));
    let (gamma_shown, _) = a
        .shim
        .screenshot_until(Duration::from_secs(5), |s| s.shows(GREEN));
    assert!(
        gamma_shown,
        "target=_blank Page Gamma should become visible"
    );

    // `tabs` lists all 3 tabs in stable order with Gamma active.
    let list = a.shim.ok("tabs", json!({})).text();
    assert!(list.contains("[1] \"Page Alpha\""), "{list}");
    assert!(list.contains("[2] \"Page Beta\""), "{list}");
    assert!(list.contains("[3] [active] \"Page Gamma\""), "{list}");

    // Switch back to Alpha by title substring + screenshot: true -> no reload!
    let switched = a
        .shim
        .ok("tab", json!({"match": "alpha", "screenshot": true}));
    let shot = Image::from_result(&switched.raw["result"]);
    assert!(
        shot.shows(ORANGE),
        "tab(match: alpha, screenshot: true) should show Alpha: {shot:?}"
    );
    let alpha_after = a.shim.ok("read_screen", json!({})).text();
    assert!(
        alpha_after.contains("Count 1"),
        "switching back to Alpha must preserve DOM state without reloading: {alpha_after}"
    );
    assert_eq!(
        a.web.requests_for("/a").len(),
        1,
        "Page Alpha should have been fetched only once"
    );

    // Switch to Beta by id with explicit action: "switch".
    a.shim.ok("tab", json!({"id": 2, "action": "switch"}));
    let beta_text = a.shim.ok("read_screen", json!({})).text();
    assert!(beta_text.contains("Beta Marker"), "{beta_text}");

    // Close Gamma by id with action: "close".
    let closed = a.shim.ok("tab", json!({"id": 3, "action": "close"})).text();
    assert!(closed.contains("Closed tab [3]"), "{closed}");

    let after_close = a.shim.ok("tabs", json!({})).text();
    assert!(after_close.contains("[1] \"Page Alpha\""), "{after_close}");
    assert!(
        after_close.contains("[2] [active] \"Page Beta\""),
        "{after_close}"
    );
    assert!(
        !after_close.contains("Page Gamma"),
        "closed tab must disappear from tabs: {after_close}"
    );

    // Non-matching id / match and ambiguous match fail cleanly.
    let bad_id = a.shim.call("tab", json!({"id": 99}));
    assert!(bad_id.is_error(), "{}", bad_id.raw);
    let bad_match = a.shim.call("tab", json!({"match": "no-such-tab"}));
    assert!(bad_match.is_error(), "{}", bad_match.raw);
    let ambiguous = a.shim.call("tab", json!({"match": "Page"}));
    assert!(
        ambiguous.is_error(),
        "ambiguous match across Alpha & Beta must fail cleanly: {}",
        ambiguous.raw
    );
    let bad_action = a.shim.request(
        "tools/call",
        json!({"name": "tab", "arguments": {"id": 1, "action": "reload"}}),
    );
    assert!(
        bad_action["error"].is_object(),
        "invalid action must return JSON-RPC error: {bad_action}"
    );
}

#[test]
fn tabs_tracks_private_window_tabs_and_redacts_query_secrets() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }

    a.web.page(
        "/normal",
        Page::solid("Normal Tab", ORANGE, "")
            .header("Set-Cookie: hc_tab=normal; Max-Age=86400; Path=/"),
    );
    let secret_path = "/secret?tab=priv&access_token=supersecret987";
    a.web
        .page(secret_path, Page::solid("Private Tab", YELLOW, ""));

    a.shim.ok(
        "open_url",
        json!({"url": a.web.url("/normal"), "screenshot": false}),
    );
    a.shim.ok(
        "open_url",
        json!({
            "url": a.web.url(secret_path),
            "private": true,
            "new_tab": true,
            "screenshot": false
        }),
    );

    let list = a.shim.ok("tabs", json!({})).text();
    assert!(list.contains("[1] \"Normal Tab\""), "{list}");
    assert!(
        list.contains("(private)"),
        "private tab must be tagged: {list}"
    );
    assert!(
        !list.contains("supersecret987"),
        "tabs must redact secret query param: {list}"
    );
    assert!(
        list.contains("access_token=[REDACTED]"),
        "expected redacted placeholder in tabs: {list}"
    );

    // Switch back to the normal window tab and confirm it comes to front.
    let back = a.shim.ok("tab", json!({"id": 1, "screenshot": true}));
    assert!(
        Image::from_result(&back.raw["result"]).shows(ORANGE),
        "switching from private window back to normal tab should show normal tab"
    );
}
