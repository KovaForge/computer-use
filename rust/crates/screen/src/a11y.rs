//! Accessibility client for the isolated screen:
//! - Chromium DevTools (`Accessibility.getFullAXTree`) when the front window is
//!   the session's browser.
//! - AT-SPI2 over the screen's private accessibility bus for native apps (Qt,
//!   GTK, Electron) with reconnectable D-Bus connection, DFS order, and GTK4
//!   window-relative coordinate fallback.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use domain::limits::is_browser;
use ports::{
    Action, Button, Control, ControlTarget, InputGate, Point, PressedControl, ScreenError,
};
use serde_json::{Value, json};
use tokio::time::timeout;
use zbus::{Connection, OwnedObjectPath};

use crate::SIZE;
use crate::browser::Tab;
use crate::devtools::DevTools;
use crate::process::ScreenChild;

const REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE_IFACE: &str = "org.a11y.atspi.Accessible";
const COMPONENT_IFACE: &str = "org.a11y.atspi.Component";
const ACTION_IFACE: &str = "org.a11y.atspi.Action";
const TEXT_IFACE: &str = "org.a11y.atspi.Text";
const EDITABLE_TEXT_IFACE: &str = "org.a11y.atspi.EditableText";

const WALK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_NODES: usize = 500;
const MAX_DEPTH: usize = 32;
const MAX_VALUE_CHARS: usize = 160;
const MAX_READ_BYTES: usize = 16 * 1024;
const MAX_CDP_BOUNDS: usize = 80;

// AT-SPI2 state bits & role codes (atspi-constants.h).
const STATE_DEFUNCT: u32 = 6;
const STATE_EDITABLE: u32 = 7;
const STATE_ENABLED: u32 = 8;
const STATE_SENSITIVE: u32 = 24;
const STATE_SHOWING: u32 = 25;
const STATE_VISIBLE: u32 = 30;
const STATE_LABELS: &[(u32, &str)] = &[
    (12, "focused"),
    (4, "checked"),
    (23, "selected"),
    (10, "expanded"),
    (20, "pressed"),
];

const ROLE_FRAME: u32 = 23;
const ROLE_PASSWORD_TEXT: u32 = 40;
const ROLE_WINDOW: u32 = 69;
const ROLE_APPLICATION: u32 = 75;
const ROLE_DOCUMENT_WEB: u32 = 95;

#[derive(Default)]
pub(crate) struct A11yCache {
    front_pid: Option<u32>,
    entries: Vec<CachedControl>,
}

#[derive(Clone, Copy)]
struct PageViewport {
    dpr: f64,
    vw: f64,
    vh: f64,
    cx: f64,
    cy: f64,
}

impl Default for PageViewport {
    fn default() -> Self {
        Self {
            dpr: 1.0,
            vw: f64::from(SIZE.0),
            vh: f64::from(SIZE.1),
            cx: 0.0,
            cy: 0.0,
        }
    }
}

#[derive(Clone)]
struct CachedControl {
    control: Control,
    enabled: bool,
    backend: ControlBackend,
}

#[derive(Clone)]
enum ControlBackend {
    AtSpi {
        bus: String,
        path: OwnedObjectPath,
        has_action: bool,
        has_editable: bool,
    },
    Cdp {
        session: String,
        backend_node_id: i64,
        viewport: PageViewport,
    },
}

struct RoleMeta {
    name: &'static str,
    interactive: bool,
    value: bool,
    text: bool,
    non_interactive_text: bool,
}

fn role_meta(role: u32) -> RoleMeta {
    let m = |name, interactive, value, text, non_interactive_text| RoleMeta {
        name,
        interactive,
        value,
        text,
        non_interactive_text,
    };
    match role {
        43 => m("push button", true, false, true, false),
        62 => m("toggle button", true, false, false, false),
        7 => m("check box", true, false, false, false),
        44 => m("radio button", true, false, false, false),
        11 => m("combo box", true, true, false, false),
        79 | 61 => m("text", true, true, false, false),
        ROLE_PASSWORD_TEXT => m("password text", true, false, false, false),
        88 => m("link", true, false, true, false),
        33 => m("menu", true, false, false, false),
        35 => m("menu item", true, false, true, false),
        8 => m("check menu item", true, false, false, false),
        45 => m("radio menu item", true, false, false, false),
        37 => m("page tab", true, false, true, false),
        32 => m("list item", true, false, true, false),
        91 => m("tree item", true, false, true, false),
        51 => m("slider", true, false, false, false),
        52 => m("spin button", true, true, false, false),
        29 => m("label", false, false, true, true),
        83 => m("heading", false, false, true, true),
        73 => m("paragraph", false, false, true, true),
        116 => m("static", false, false, true, true),
        _ => m("control", false, false, false, false),
    }
}

async fn require_gate(gate: &dyn InputGate) -> Result<(), ScreenError> {
    if gate.ask(false).await {
        Ok(())
    } else {
        Err(ScreenError("the input was stopped".to_owned()))
    }
}

fn fill_actions(at: Option<Point>, new_text: &str, enter: bool) -> Vec<Action> {
    let mut actions = Vec::with_capacity(5);
    if let Some(at) = at {
        actions.push(Action::Click {
            at,
            button: Button::Left,
            count: 1,
        });
    }
    actions.push(Action::Key("ctrl+a".to_owned()));
    actions.push(Action::Key("BackSpace".to_owned()));
    if !new_text.is_empty() {
        actions.push(Action::Type(new_text.to_owned()));
    }
    if enter {
        actions.push(Action::Key("Return".to_owned()));
    }
    actions
}

fn secret_err(control: &Control) -> ScreenError {
    ScreenError(format!(
        "refusing to fill password/secret field #{} ({:?}); ask the user to enter it",
        control.id, control.name
    ))
}

impl ScreenChild {
    pub(crate) async fn list_controls(
        &self,
        find: Option<String>,
        role: Option<String>,
    ) -> Result<Option<Vec<Control>>, ScreenError> {
        let Some((front_pid, entries)) = self.scan_controls().await? else {
            return Ok(None);
        };
        let find_lc = find.as_deref().map(str::to_lowercase);
        let role_lc = role.as_deref().map(str::to_lowercase);
        let filtered: Vec<Control> = entries
            .iter()
            .map(|e| &e.control)
            .filter(|c| {
                role_lc
                    .as_deref()
                    .is_none_or(|r| c.role.to_lowercase().contains(r))
                    && find_lc.as_deref().is_none_or(|q| {
                        c.name.to_lowercase().contains(q)
                            || c.value
                                .as_deref()
                                .is_some_and(|v| v.to_lowercase().contains(q))
                    })
            })
            .cloned()
            .collect();
        if let Ok(mut cache) = self.a11y.lock() {
            cache.front_pid = front_pid;
            cache.entries = entries;
        }
        Ok(Some(filtered))
    }

    pub(crate) async fn read_screen_text(&self) -> Result<Option<String>, ScreenError> {
        if let Some((devtools, tab)) = self.front_browser_tab().await
            && let Some(lines) = cdp_read_text(&devtools, &tab).await
        {
            return Ok(format_lines(lines));
        }
        let Some((conn, app_bus, app_path)) = self.front_accessible().await? else {
            return Ok(None);
        };
        let lines = timeout(WALK_TIMEOUT, collect_text(&conn, app_bus, app_path))
            .await
            .unwrap_or_default();
        Ok(format_lines(lines))
    }

    pub(crate) async fn press_a11y_control(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
        gate: &dyn InputGate,
    ) -> Result<PressedControl, ScreenError> {
        let chosen = match target {
            ControlTarget::Id(id) => {
                let current_front = self.status().await?.front;
                self.a11y
                    .lock()
                    .ok()
                    .and_then(|c| {
                        (c.front_pid == current_front)
                            .then(|| c.entries.iter().find(|e| e.control.id == id).cloned())
                            .flatten()
                    })
                    .ok_or_else(|| {
                        ScreenError(format!(
                            "no control #{id} for the current front window; call `controls` first"
                        ))
                    })?
            }
            ControlTarget::Name(query) => {
                let Some((front_pid, entries)) = self.scan_controls().await? else {
                    return Err(ScreenError(
                        "the front app exposes no accessibility controls; use `click` or `type`"
                            .to_owned(),
                    ));
                };
                if gate.stopped() {
                    return Err(ScreenError("the input was stopped".to_owned()));
                }
                let matched = match_by_name(&entries, &query)?;
                if let Ok(mut cache) = self.a11y.lock() {
                    cache.front_pid = front_pid;
                    cache.entries = entries;
                }
                matched
            }
        };

        if !chosen.enabled {
            return Err(ScreenError(format!(
                "control #{} ({} {:?}) is disabled",
                chosen.control.id, chosen.control.role, chosen.control.name
            )));
        }
        if chosen.control.role == "slider" {
            return Err(ScreenError(format!(
                "control #{} ({:?}) is a slider; click it to focus and use arrow keys",
                chosen.control.id, chosen.control.name
            )));
        }
        if text.is_some() && chosen.control.secret {
            return Err(secret_err(&chosen.control));
        }

        match chosen.backend {
            ControlBackend::Cdp {
                session,
                backend_node_id,
                viewport,
            } => {
                self.press_cdp_control(
                    &chosen.control,
                    &session,
                    backend_node_id,
                    viewport,
                    text,
                    enter,
                    gate,
                )
                .await
            }
            ControlBackend::AtSpi {
                bus,
                path,
                has_action,
                has_editable,
            } => {
                self.press_atspi_control(
                    &chosen.control,
                    &bus,
                    &path,
                    has_action,
                    has_editable,
                    text,
                    enter,
                    gate,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn press_cdp_control(
        &self,
        control: &Control,
        session: &str,
        backend_node_id: i64,
        viewport: PageViewport,
        text: Option<String>,
        enter: bool,
        gate: &dyn InputGate,
    ) -> Result<PressedControl, ScreenError> {
        let Some((devtools, tab)) = self.front_browser_tab().await else {
            return Err(ScreenError(
                "the browser is no longer the front window; call `controls` again".to_owned(),
            ));
        };
        if tab.session != session {
            return Err(ScreenError(
                "the active browser tab changed; call `controls` again".to_owned(),
            ));
        }
        if text.is_some() && cdp_is_password_node(&devtools, session, backend_node_id).await? {
            return Err(secret_err(control));
        }

        require_gate(gate).await?;
        let _ = devtools
            .call(
                "DOM.scrollIntoViewIfNeeded",
                json!({"backendNodeId": backend_node_id}),
                Some(session),
            )
            .await;

        let live_center = cdp_node_center(&devtools, session, backend_node_id, viewport).await;

        if let Some(new_text) = text {
            if live_center.is_none() {
                require_gate(gate).await?;
                devtools
                    .call(
                        "DOM.focus",
                        json!({"backendNodeId": backend_node_id}),
                        Some(session),
                    )
                    .await
                    .map_err(|e| {
                        ScreenError(format!(
                            "couldn't focus control #{} ({:?}): {e}; call `controls` again",
                            control.id, control.name
                        ))
                    })?;
            }
            self.act_batch_and_settle(fill_actions(live_center, &new_text, enter), gate)
                .await?;
            let suffix = if enter { " and pressed Return" } else { "" };
            return Ok(PressedControl {
                summary: format!(
                    "Filled {} {:?} (#{}, {} chars){suffix}.",
                    control.role,
                    control.name,
                    control.id,
                    new_text.chars().count()
                ),
            });
        }

        if let Some(at) = live_center.or(control.center) {
            self.act_and_settle(
                Action::Click {
                    at,
                    button: Button::Left,
                    count: 1,
                },
                gate,
            )
            .await?;
            return Ok(PressedControl {
                summary: format!(
                    "Clicked {} {:?} (#{}) at ({}, {}).",
                    control.role, control.name, control.id, at.x, at.y
                ),
            });
        }

        require_gate(gate).await?;
        let watch = self.watch_navigation().await;
        let before = self.status().await?.commits;
        if !cdp_dom_click(&devtools, session, backend_node_id).await {
            return Err(ScreenError(format!(
                "control #{} ({} {:?}) has no visible bounds and couldn't be activated",
                control.id, control.role, control.name
            )));
        }
        let _ = self.settled_since(before, gate).await;
        if let Some(watch) = watch {
            let _ = self.follow_navigation(watch, gate).await;
        }
        Ok(PressedControl {
            summary: format!(
                "Pressed {} {:?} (#{}) via browser.",
                control.role, control.name, control.id
            ),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn press_atspi_control(
        &self,
        control: &Control,
        bus: &str,
        path: &OwnedObjectPath,
        has_action: bool,
        has_editable: bool,
        text: Option<String>,
        enter: bool,
        gate: &dyn InputGate,
    ) -> Result<PressedControl, ScreenError> {
        let conn = self.connect_a11y().await?;

        if let Some(new_text) = text {
            if let Some(conn) = &conn
                && dbus_call(conn, bus, path.as_str(), ACCESSIBLE_IFACE, "GetRole")
                    .await
                    .and_then(|m| m.body().deserialize::<u32>())
                    .ok()
                    == Some(ROLE_PASSWORD_TEXT)
            {
                return Err(secret_err(control));
            }
            let before = self.status().await?.commits;
            let mut via_a11y = false;
            if has_editable && let Some(conn) = &conn {
                require_gate(gate).await?;
                via_a11y = set_editable_text(conn, bus, path, &new_text).await;
            }
            if via_a11y {
                if enter {
                    self.act_and_settle(Action::Key("Return".to_owned()), gate)
                        .await?;
                } else {
                    let _ = self.settled_since(before, gate).await;
                }
            } else {
                let Some(at) = control.center else {
                    return Err(ScreenError(format!(
                        "couldn't fill control #{} ({:?}): it isn't editable over AT-SPI and has no screen bounds",
                        control.id, control.name
                    )));
                };
                self.act_batch_and_settle(fill_actions(Some(at), &new_text, enter), gate)
                    .await?;
            }
            let via = if via_a11y {
                "via AT-SPI"
            } else {
                "via click and typing"
            };
            let suffix = if enter { " and pressed Return" } else { "" };
            return Ok(PressedControl {
                summary: format!(
                    "Filled {} {:?} (#{}, {} chars) {via}{suffix}.",
                    control.role,
                    control.name,
                    control.id,
                    new_text.chars().count()
                ),
            });
        }

        let before = self.status().await?.commits;
        if has_action && let Some(conn) = &conn {
            require_gate(gate).await?;
            if do_action_zero(conn, bus, path).await {
                let _ = self.settled_since(before, gate).await;
                return Ok(PressedControl {
                    summary: format!(
                        "Pressed {} {:?} (#{}) via AT-SPI.",
                        control.role, control.name, control.id
                    ),
                });
            }
        }
        let Some(at) = control.center else {
            return Err(ScreenError(format!(
                "control #{} ({} {:?}) has no AT-SPI action and no screen bounds to click",
                control.id, control.role, control.name
            )));
        };
        self.act_and_settle(
            Action::Click {
                at,
                button: Button::Left,
                count: 1,
            },
            gate,
        )
        .await?;
        Ok(PressedControl {
            summary: format!(
                "Clicked {} {:?} (#{}) at ({}, {}).",
                control.role, control.name, control.id, at.x, at.y
            ),
        })
    }

    async fn front_browser_tab(&self) -> Option<(Arc<DevTools>, Tab)> {
        let front = self.status().await.ok()?.front?;
        if !self.apps.of(front).is_some_and(|app| is_browser(&app)) {
            return None;
        }
        self.browser
            .lock()
            .await
            .as_ref()
            .and_then(crate::browser::Browser::active_tab)
    }

    async fn connect_a11y(&self) -> Result<Option<Connection>, ScreenError> {
        let bus = self.ensure_bus().await;
        let Some(addr) = bus.a11y_address.as_deref() else {
            return Ok(None);
        };
        let mut slot = bus.a11y_conn.lock().await;
        if let Some(conn) = slot.as_ref() {
            return Ok(Some(conn.clone()));
        }
        let Ok(conn) = zbus::connection::Builder::address(addr).build().await else {
            return Ok(None);
        };
        *slot = Some(conn.clone());
        Ok(Some(conn))
    }

    async fn front_accessible(
        &self,
    ) -> Result<Option<(Connection, String, OwnedObjectPath)>, ScreenError> {
        let front_pid = self.status().await?.front;
        let Some(conn) = self.connect_a11y().await? else {
            return Ok(None);
        };
        let Ok(children) = dbus_call(
            &conn,
            REGISTRY_DEST,
            ROOT_PATH,
            ACCESSIBLE_IFACE,
            "GetChildren",
        )
        .await
        .and_then(|m| m.body().deserialize::<Vec<(String, OwnedObjectPath)>>()) else {
            if let Some(bus) = self.bus.get() {
                *bus.a11y_conn.lock().await = None;
            }
            return Ok(None);
        };
        if let Some(target_pid) = front_pid {
            let mut fallback = None;
            for (bus_name, path) in &children {
                if let Some(pid) = connection_pid(&conn, bus_name).await {
                    if pid == target_pid {
                        return Ok(Some((conn, bus_name.clone(), path.clone())));
                    }
                    if fallback.is_none() && has_ancestor(pid, target_pid) {
                        fallback = Some((bus_name.clone(), path.clone()));
                    }
                }
            }
            return Ok(fallback.map(|(b, p)| (conn, b, p)));
        }
        Ok((children.len() == 1)
            .then(|| children.into_iter().next().map(|(b, p)| (conn, b, p)))
            .flatten())
    }

    async fn scan_controls(
        &self,
    ) -> Result<Option<(Option<u32>, Vec<CachedControl>)>, ScreenError> {
        let front_pid = self.status().await?.front;
        if let Some((devtools, tab)) = self.front_browser_tab().await
            && let Some(entries) = cdp_scan_controls(&devtools, &tab).await
        {
            return Ok(Some((front_pid, entries)));
        }
        let Some((conn, app_bus, app_path)) = self.front_accessible().await? else {
            return Ok(None);
        };
        let found = timeout(WALK_TIMEOUT, collect_controls(&conn, app_bus, app_path))
            .await
            .unwrap_or_default();
        Ok(Some((front_pid, found)))
    }
}

fn has_ancestor(mut pid: u32, target: u32) -> bool {
    for _ in 0..4 {
        let Some(parent) = parent_pid(pid) else {
            return false;
        };
        if parent == target {
            return true;
        }
        if parent <= 1 || parent == pid {
            return false;
        }
        pid = parent;
    }
    false
}

// ---------------------------------------------------------------------------
// Chromium DevTools (CDP) Accessibility Bridge
// ---------------------------------------------------------------------------

async fn cdp_fetch_tree(devtools: &DevTools, session: &str) -> Option<Vec<Value>> {
    let reply = timeout(
        WALK_TIMEOUT,
        devtools.call("Accessibility.getFullAXTree", json!({}), Some(session)),
    )
    .await
    .ok()?
    .ok()?;
    reply["nodes"].as_array().cloned()
}

async fn cdp_resolve_and_call(
    devtools: &DevTools,
    session: &str,
    backend_node_id: i64,
    function_decl: &str,
) -> Option<Value> {
    let resolved = timeout(
        Duration::from_secs(1),
        devtools.call(
            "DOM.resolveNode",
            json!({"backendNodeId": backend_node_id}),
            Some(session),
        ),
    )
    .await
    .ok()?
    .ok()?;
    let object_id = resolved["object"]["objectId"].as_str()?;
    let res = timeout(
        Duration::from_secs(1),
        devtools.call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": function_decl,
                "returnByValue": true
            }),
            Some(session),
        ),
    )
    .await;
    let _ = devtools
        .call(
            "Runtime.releaseObject",
            json!({"objectId": object_id}),
            Some(session),
        )
        .await;
    let res = res.ok()?.ok()?;
    res["exceptionDetails"]
        .is_null()
        .then(|| res["result"]["value"].clone())
}

async fn cdp_page_meta(devtools: &DevTools, session: &str) -> (PageViewport, HashSet<String>) {
    const JS: &str = r#"(() => {
const pw=[], isS=e=>{if(!e||!e.getAttribute)return false;
const t=(e.getAttribute('type')||'').toLowerCase(), a=(e.getAttribute('autocomplete')||'').toLowerCase();
if(t==='password'||a==='current-password'||a==='new-password'||a==='one-time-code')return true;
try{const s=getComputedStyle(e);return !!(s&&s.webkitTextSecurity&&s.webkitTextSecurity!=='none');}catch(_){return false;}};
const add=(r,e)=>{const ls=[e.getAttribute('aria-label'),e.labels&&e.labels[0]&&e.labels[0].textContent,e.placeholder,e.name,e.id];
const lb=e.getAttribute('aria-labelledby');
if(lb&&r.getElementById)ls.push(lb.trim().split(/\s+/).map(i=>(r.getElementById(i)||{}).textContent||'').join(' '));
for(const l of ls){const s=String(l||'').trim().toLowerCase();if(s)pw.push(s);}};
const walk=r=>{if(!r||!r.querySelectorAll)return;
for(const e of r.querySelectorAll('input,textarea,[contenteditable]'))if(isS(e))add(r,e);
for(const e of r.querySelectorAll('*')){if(e.shadowRoot)walk(e.shadowRoot);
if(e.tagName==='IFRAME')try{if(e.contentDocument)walk(e.contentDocument);}catch(_){}}};
walk(document); const dpr=devicePixelRatio||1;
return {dpr,vw:innerWidth||1280,vh:innerHeight||800,cx:Math.max(0,outerWidth-innerWidth*dpr),cy:Math.max(0,outerHeight-innerHeight*dpr),pw};
})()"#;
    let Ok(Ok(res)) = timeout(
        Duration::from_secs(1),
        devtools.call(
            "Runtime.evaluate",
            json!({"expression": JS, "returnByValue": true}),
            Some(session),
        ),
    )
    .await
    else {
        return (PageViewport::default(), HashSet::new());
    };
    let v = &res["result"]["value"];
    let dpr = v["dpr"]
        .as_f64()
        .filter(|d| d.is_finite() && (0.1..=8.0).contains(d))
        .unwrap_or(1.0);
    let vp = PageViewport {
        dpr,
        vw: v["vw"].as_f64().unwrap_or(f64::from(SIZE.0)),
        vh: v["vh"].as_f64().unwrap_or(f64::from(SIZE.1)),
        cx: v["cx"].as_f64().unwrap_or(0.0),
        cy: v["cy"].as_f64().unwrap_or(0.0),
    };
    let pw = v["pw"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    (vp, pw)
}

async fn cdp_is_password_node(
    devtools: &DevTools,
    session: &str,
    backend_node_id: i64,
) -> Result<bool, ScreenError> {
    const JS: &str = r#"function(){try{
const g=Element.prototype.getAttribute, t=(g.call(this,'type')||'').toLowerCase(), a=(g.call(this,'autocomplete')||'').toLowerCase();
if(t==='password'||a==='current-password'||a==='new-password'||a==='one-time-code')return true;
const d=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'type');
if(d&&d.get&&this instanceof HTMLInputElement&&String(d.get.call(this)||'').toLowerCase()==='password')return true;
const s=getComputedStyle(this);return !!(s&&s.webkitTextSecurity&&s.webkitTextSecurity!=='none');
}catch(_){return true;}}"#;
    cdp_resolve_and_call(devtools, session, backend_node_id, JS)
        .await
        .and_then(|v| v.as_bool())
        .ok_or_else(|| {
            ScreenError(
                "couldn't verify whether the target web field is a password input; call `controls` again"
                    .to_owned(),
            )
        })
}

async fn cdp_dom_click(devtools: &DevTools, session: &str, backend_node_id: i64) -> bool {
    cdp_resolve_and_call(
        devtools,
        session,
        backend_node_id,
        "function(){if(typeof this.click==='function'){this.click();return true;}return false;}",
    )
    .await
    .and_then(|v| v.as_bool())
    .unwrap_or(false)
}

async fn cdp_node_center(
    devtools: &DevTools,
    session: &str,
    backend_node_id: i64,
    vp: PageViewport,
) -> Option<Point> {
    let res = timeout(
        Duration::from_millis(300),
        devtools.call(
            "DOM.getContentQuads",
            json!({"backendNodeId": backend_node_id}),
            Some(session),
        ),
    )
    .await
    .ok()?
    .ok()?;
    let q = res["quads"].as_array()?.first()?.as_array()?;
    if q.len() < 8 {
        return None;
    }
    let xs = [
        q[0].as_f64()?,
        q[2].as_f64()?,
        q[4].as_f64()?,
        q[6].as_f64()?,
    ];
    let ys = [
        q[1].as_f64()?,
        q[3].as_f64()?,
        q[5].as_f64()?,
        q[7].as_f64()?,
    ];
    let (min_x, max_x) = (
        xs.into_iter().fold(f64::INFINITY, f64::min),
        xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
    );
    let (min_y, max_y) = (
        ys.into_iter().fold(f64::INFINITY, f64::min),
        ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
    );
    if max_x <= min_x || max_y <= min_y {
        return None;
    }
    let (vx, vy) = ((min_x + max_x) * 0.5, (min_y + max_y) * 0.5);
    if !(0.0..vp.vw).contains(&vx) || !(0.0..vp.vh).contains(&vy) {
        return None;
    }
    point_on_screen(
        (vx * vp.dpr + vp.cx).round() as i32,
        (vy * vp.dpr + vp.cy).round() as i32,
    )
}

fn cdp_dfs_order(nodes: &[Value]) -> Vec<&Value> {
    let Some(root) = nodes.first() else {
        return Vec::new();
    };
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|n| Some((n["nodeId"].as_str()?, n)))
        .collect();
    let (mut ordered, mut stack, mut seen) = (
        Vec::with_capacity(nodes.len().min(MAX_NODES * 2)),
        vec![root],
        HashSet::new(),
    );
    while let Some(node) = stack.pop() {
        let Some(id) = node["nodeId"].as_str().filter(|id| seen.insert(*id)) else {
            continue;
        };
        let _ = id;
        ordered.push(node);
        if let Some(children) = node["childIds"].as_array() {
            for cid in children.iter().rev() {
                if let Some(child) = cid.as_str().and_then(|s| by_id.get(s)) {
                    stack.push(child);
                }
            }
        }
    }
    ordered
}

fn cdp_role_label(role: &str) -> Option<&'static str> {
    Some(match role {
        "button" => "push button",
        "link" => "link",
        "textbox" | "searchbox" => "text",
        "combobox" => "combo box",
        "checkbox" => "check box",
        "radio" => "radio button",
        "tab" => "page tab",
        "menuitem" => "menu item",
        "menuitemcheckbox" => "check menu item",
        "menuitemradio" => "radio menu item",
        "slider" => "slider",
        "spinbutton" => "spin button",
        "switch" => "toggle button",
        "option" => "list item",
        "treeitem" => "tree item",
        _ => return None,
    })
}

fn cdp_prop_bool(node: &Value, prop: &str) -> bool {
    node["properties"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["name"] == prop)
        .is_some_and(|p| match &p["value"]["value"] {
            Value::Bool(b) => *b,
            Value::String(s) => s == "true" || s == "mixed",
            _ => false,
        })
}

async fn cdp_scan_controls(devtools: &DevTools, tab: &Tab) -> Option<Vec<CachedControl>> {
    let (nodes, (viewport, pw_labels)) = tokio::join!(
        cdp_fetch_tree(devtools, &tab.session),
        cdp_page_meta(devtools, &tab.session)
    );
    let nodes = nodes?;
    let mut raw = Vec::new();
    for node in cdp_dfs_order(&nodes) {
        if raw.len() >= MAX_NODES {
            break;
        }
        if node["ignored"].as_bool().unwrap_or(false) {
            continue;
        }
        let role_raw = node["role"]["value"].as_str().unwrap_or_default();
        let (Some(role), Some(backend_node_id)) =
            (cdp_role_label(role_raw), node["backendDOMNodeId"].as_i64())
        else {
            continue;
        };
        let name = node["name"]["value"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let editable = matches!(
            role_raw,
            "textbox" | "searchbox" | "combobox" | "spinbutton"
        ) || cdp_prop_bool(node, "editable");
        let secret = is_secret_name(&name)
            || (!name.is_empty() && pw_labels.contains(&name.to_lowercase()))
            || node["value"]["value"]
                .as_str()
                .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c == '•' || c == '*'));
        let value = (!secret && editable)
            .then(|| {
                node["value"]["value"]
                    .as_str()
                    .map(truncate_value)
                    .filter(|v| !v.is_empty())
            })
            .flatten();
        if name.is_empty() && value.is_none() && !editable && !secret {
            continue;
        }
        let disabled = cdp_prop_bool(node, "disabled");
        let mut states: Vec<String> = ["focused", "checked", "selected", "expanded", "pressed"]
            .into_iter()
            .filter(|p| cdp_prop_bool(node, p))
            .map(str::to_owned)
            .collect();
        for (flag, label) in [
            (editable, "editable"),
            (disabled, "disabled"),
            (secret, "secret"),
        ] {
            if flag {
                states.push(label.to_owned());
            }
        }
        let id = u32::try_from(raw.len() + 1).unwrap_or(u32::MAX);
        raw.push(CachedControl {
            control: Control {
                id,
                role: role.to_owned(),
                name,
                value,
                center: None,
                states,
                secret,
            },
            enabled: !disabled,
            backend: ControlBackend::Cdp {
                session: tab.session.clone(),
                backend_node_id,
                viewport,
            },
        });
    }
    for entry in raw.iter_mut().take(MAX_CDP_BOUNDS) {
        if let ControlBackend::Cdp {
            session,
            backend_node_id,
            viewport,
        } = &entry.backend
        {
            entry.control.center =
                cdp_node_center(devtools, session, *backend_node_id, *viewport).await;
        }
    }
    Some(raw)
}

async fn cdp_read_text(devtools: &DevTools, tab: &Tab) -> Option<Vec<String>> {
    let (nodes, (_, pw_labels)) = tokio::join!(
        cdp_fetch_tree(devtools, &tab.session),
        cdp_page_meta(devtools, &tab.session)
    );
    let mut lines: Vec<String> = Vec::new();
    for node in cdp_dfs_order(&nodes?) {
        if node["ignored"].as_bool().unwrap_or(false) {
            continue;
        }
        let role = node["role"]["value"].as_str().unwrap_or_default();
        if !matches!(
            role,
            "StaticText" | "heading" | "paragraph" | "link" | "button" | "tab" | "menuitem"
        ) {
            continue;
        }
        let text = node["name"]["value"].as_str().unwrap_or_default().trim();
        if text.is_empty()
            || is_secret_name(text)
            || pw_labels.contains(&text.to_lowercase())
            || text.chars().all(|c| c == '•')
        {
            continue;
        }
        if lines.last().map(String::as_str) != Some(text) {
            lines.push(text.to_owned());
        }
    }
    Some(lines)
}

// ---------------------------------------------------------------------------
// Native AT-SPI2 Tree Walk (DFS pre-order, direct D-Bus, GTK4 fallback)
// ---------------------------------------------------------------------------

struct NodeInfo {
    role: u32,
    states: Vec<u32>,
    ifaces: Vec<String>,
    name: String,
    children: Vec<(String, OwnedObjectPath)>,
}

async fn fetch_node(conn: &Connection, bus: &str, path: &str) -> Option<NodeInfo> {
    let (role, states, ifaces, name, children) = tokio::join!(
        async {
            dbus_call(conn, bus, path, ACCESSIBLE_IFACE, "GetRole")
                .await?
                .body()
                .deserialize::<u32>()
        },
        async {
            dbus_call(conn, bus, path, ACCESSIBLE_IFACE, "GetState")
                .await?
                .body()
                .deserialize::<Vec<u32>>()
        },
        async {
            dbus_call(conn, bus, path, ACCESSIBLE_IFACE, "GetInterfaces")
                .await?
                .body()
                .deserialize::<Vec<String>>()
        },
        get_name(conn, bus, path),
        async {
            dbus_call(conn, bus, path, ACCESSIBLE_IFACE, "GetChildren")
                .await?
                .body()
                .deserialize::<Vec<(String, OwnedObjectPath)>>()
        },
    );
    Some(NodeInfo {
        role: role.ok()?,
        states: states.unwrap_or_default(),
        ifaces: ifaces.unwrap_or_default(),
        name: name.unwrap_or_default(),
        children: children.unwrap_or_default(),
    })
}

fn node_visible(role: u32, states: &[u32], depth: usize) -> bool {
    !has_state(states, STATE_DEFUNCT)
        && (depth <= 1
            || matches!(
                role,
                ROLE_APPLICATION | ROLE_FRAME | ROLE_WINDOW | ROLE_DOCUMENT_WEB
            )
            || has_state(states, STATE_SHOWING)
            || has_state(states, STATE_VISIBLE))
}

fn push_children(
    stack: &mut Vec<(String, OwnedObjectPath, usize)>,
    parent_bus: &str,
    children: Vec<(String, OwnedObjectPath)>,
    depth: usize,
) {
    for (cbus, cpath) in children.into_iter().rev() {
        let target = if cbus.is_empty() {
            parent_bus.to_owned()
        } else {
            cbus
        };
        stack.push((target, cpath, depth + 1));
    }
}

async fn collect_controls(
    conn: &Connection,
    root_bus: String,
    root_path: OwnedObjectPath,
) -> Vec<CachedControl> {
    let (mut out, mut stack, mut visited) = (Vec::new(), vec![(root_bus, root_path, 0usize)], 0);
    while let Some((bus, path, depth)) = stack.pop() {
        if visited >= MAX_NODES {
            break;
        }
        if depth > MAX_DEPTH {
            continue;
        }
        visited += 1;
        let Some(node) = fetch_node(conn, &bus, path.as_str()).await else {
            continue;
        };
        if !node_visible(node.role, &node.states, depth) {
            continue;
        }
        let has = |iface: &str| node.ifaces.iter().any(|i| i == iface);
        let (has_action, has_editable, has_text, has_component) = (
            has(ACTION_IFACE),
            has(EDITABLE_TEXT_IFACE),
            has(TEXT_IFACE),
            has(COMPONENT_IFACE),
        );
        let meta = role_meta(node.role);
        let editable = has_editable || has_state(&node.states, STATE_EDITABLE);
        let is_container = matches!(
            node.role,
            ROLE_APPLICATION | ROLE_FRAME | ROLE_WINDOW | ROLE_DOCUMENT_WEB
        );
        let interactive = meta.interactive
            || editable
            || (has_action
                && !is_container
                && !meta.non_interactive_text
                && !node.name.trim().is_empty());

        if interactive && depth > 0 {
            let secret = node.role == ROLE_PASSWORD_TEXT || is_secret_name(&node.name);
            let value = if has_text && !secret && (editable || meta.value) {
                get_text(conn, &bus, path.as_str())
                    .await
                    .ok()
                    .map(|t| truncate_value(&t))
                    .filter(|t| !t.is_empty())
            } else {
                None
            };
            let center = if has_component {
                get_center(conn, &bus, path.as_str()).await
            } else {
                None
            };
            let enabled =
                has_state(&node.states, STATE_ENABLED) || has_state(&node.states, STATE_SENSITIVE);
            let mut states: Vec<String> = STATE_LABELS
                .iter()
                .filter(|(bit, _)| has_state(&node.states, *bit))
                .map(|(_, label)| (*label).to_owned())
                .collect();
            for (flag, label) in [
                (editable, "editable"),
                (!enabled, "disabled"),
                (secret, "secret"),
            ] {
                if flag {
                    states.push(label.to_owned());
                }
            }
            if !node.name.trim().is_empty() || value.is_some() || editable || secret {
                let id = u32::try_from(out.len() + 1).unwrap_or(u32::MAX);
                out.push(CachedControl {
                    control: Control {
                        id,
                        role: meta.name.to_owned(),
                        name: node.name.trim().to_owned(),
                        value,
                        center,
                        states,
                        secret,
                    },
                    enabled,
                    backend: ControlBackend::AtSpi {
                        bus: bus.clone(),
                        path: path.clone(),
                        has_action,
                        has_editable,
                    },
                });
            }
        }
        push_children(&mut stack, &bus, node.children, depth);
    }
    out
}

async fn collect_text(
    conn: &Connection,
    root_bus: String,
    root_path: OwnedObjectPath,
) -> Vec<String> {
    let (mut lines, mut stack, mut visited) =
        (Vec::<String>::new(), vec![(root_bus, root_path, 0usize)], 0);
    while let Some((bus, path, depth)) = stack.pop() {
        if visited >= MAX_NODES {
            break;
        }
        if depth > MAX_DEPTH {
            continue;
        }
        visited += 1;
        let Some(node) = fetch_node(conn, &bus, path.as_str()).await else {
            continue;
        };
        if !node_visible(node.role, &node.states, depth)
            || node.role == ROLE_PASSWORD_TEXT
            || is_secret_name(&node.name)
        {
            continue;
        }
        let text = if node.ifaces.iter().any(|i| i == TEXT_IFACE) {
            get_text(conn, &bus, path.as_str())
                .await
                .ok()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
        } else if role_meta(node.role).text {
            let trimmed = node.name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        } else {
            None
        };
        if let Some(piece) = text
            && lines.last().map(String::as_str) != Some(piece.as_str())
        {
            lines.push(piece);
        }
        push_children(&mut stack, &bus, node.children, depth);
    }
    lines
}

// ---------------------------------------------------------------------------
// Shared Matching, Formatting & D-Bus Helpers
// ---------------------------------------------------------------------------

fn format_lines(lines: Vec<String>) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    let mut out = String::new();
    for line in lines {
        if !out.is_empty() {
            out.push('\n');
        }
        if out.len() + line.len() > MAX_READ_BYTES {
            out.push_str("… (truncated)");
            break;
        }
        out.push_str(&line);
    }
    Some(out)
}

fn match_by_name(entries: &[CachedControl], query: &str) -> Result<CachedControl, ScreenError> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Err(ScreenError("`name` must not be empty".to_owned()));
    }
    let exact: Vec<&CachedControl> = entries
        .iter()
        .filter(|e| e.control.name.to_lowercase() == q)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0].clone());
    }
    let matches: Vec<&CachedControl> = if !exact.is_empty() {
        exact
    } else {
        entries
            .iter()
            .filter(|e| e.control.name.to_lowercase().contains(&q))
            .collect()
    };
    match matches.as_slice() {
        [only] => Ok((*only).clone()),
        [] => {
            let available: Vec<String> = entries
                .iter()
                .filter(|e| !e.control.name.is_empty())
                .take(6)
                .map(|e| format!("#{} {:?}", e.control.id, e.control.name))
                .collect();
            let hint = if available.is_empty() {
                "call `controls` to see what is on screen".to_owned()
            } else {
                format!("available controls include: {}", available.join(", "))
            };
            Err(ScreenError(format!(
                "no control matching {query:?}; {hint}"
            )))
        }
        many => {
            let list: Vec<String> = many
                .iter()
                .take(8)
                .map(|e| format!("#{} {} {:?}", e.control.id, e.control.role, e.control.name))
                .collect();
            Err(ScreenError(format!(
                "multiple controls match {query:?}; pass `id` instead: {}",
                list.join(", ")
            )))
        }
    }
}

async fn dbus_call(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
) -> zbus::Result<zbus::Message> {
    conn.call_method(Some(dest), path, Some(iface), method, &())
        .await
}

async fn get_name(conn: &Connection, dest: &str, path: &str) -> zbus::Result<String> {
    let val: zbus::OwnedVariant = conn
        .call_method(
            Some(dest),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(ACCESSIBLE_IFACE, "Name"),
        )
        .await?
        .body()
        .deserialize()?;
    String::try_from(val)
}

async fn get_text(conn: &Connection, dest: &str, path: &str) -> zbus::Result<String> {
    conn.call_method(
        Some(dest),
        path,
        Some(TEXT_IFACE),
        "GetText",
        &(0i32, -1i32),
    )
    .await?
    .body()
    .deserialize()
}

async fn get_center(conn: &Connection, dest: &str, path: &str) -> Option<Point> {
    // SCREEN (0) then WINDOW (1) fallback for GTK4 on Wayland.
    for coord_type in [0u32, 1u32] {
        let Ok(msg) = conn
            .call_method(
                Some(dest),
                path,
                Some(COMPONENT_IFACE),
                "GetExtents",
                &coord_type,
            )
            .await
        else {
            continue;
        };
        if let Ok((x, y, w, h)) = msg.body().deserialize::<(i32, i32, i32, i32)>()
            && w > 0
            && h > 0
            && let Some(pt) = point_on_screen(x.saturating_add(w / 2), y.saturating_add(h / 2))
        {
            return Some(pt);
        }
    }
    None
}

fn point_on_screen(x: i32, y: i32) -> Option<Point> {
    let (ux, uy) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
    (ux < SIZE.0 && uy < SIZE.1).then_some(Point { x: ux, y: uy })
}

async fn do_action_zero(conn: &Connection, dest: &str, path: &OwnedObjectPath) -> bool {
    conn.call_method(
        Some(dest),
        path.as_str(),
        Some(ACTION_IFACE),
        "DoAction",
        &0i32,
    )
    .await
    .ok()
    .and_then(|m| m.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

async fn set_editable_text(
    conn: &Connection,
    dest: &str,
    path: &OwnedObjectPath,
    text: &str,
) -> bool {
    conn.call_method(
        Some(dest),
        path.as_str(),
        Some(EDITABLE_TEXT_IFACE),
        "SetTextContents",
        &text,
    )
    .await
    .ok()
    .and_then(|m| m.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

async fn connection_pid(conn: &Connection, bus_name: &str) -> Option<u32> {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetConnectionUnixProcessID",
        &bus_name,
    )
    .await
    .ok()?
    .body()
    .deserialize()
    .ok()
}

fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn has_state(bits: &[u32], state: u32) -> bool {
    bits.get((state / 32) as usize)
        .is_some_and(|word| word & (1u32 << (state % 32)) != 0)
}

fn is_secret_name(name: &str) -> bool {
    let lc = name.to_lowercase();
    [
        "password",
        "passphrase",
        "passcode",
        "secret",
        "api key",
        "access token",
        "credit card",
        "card number",
        "cvv",
        "cvc",
        "pin code",
    ]
    .iter()
    .any(|word| lc.contains(word))
}

fn truncate_value(text: &str) -> String {
    let clean = text.replace('\r', "");
    if clean.chars().count() <= MAX_VALUE_CHARS {
        return clean;
    }
    let mut out: String = clean.chars().take(MAX_VALUE_CHARS).collect();
    out.push('…');
    out
}
