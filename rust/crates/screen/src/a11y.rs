//! AT-SPI2 accessibility client over the screen's private accessibility bus.
//!
//! Lets agents inspect controls (`controls`), read visible window text
//! (`read_screen`), and press or fill controls by id or name (`press_control`)
//! for apps on the isolated screen that publish an AT-SPI tree (Qt, GTK,
//! Chromium, Firefox). Apps that publish no tree simply return `Ok(None)`.

use std::collections::VecDeque;
use std::time::Duration;

use ports::{Action, Button, Control, ControlTarget, Point, PressedControl, ScreenError};
use tokio::time::timeout;
use zbus::proxy::{Builder as ProxyBuilder, CacheProperties};
use zbus::{Connection, OwnedObjectPath, Proxy};

use crate::SIZE;
use crate::process::{Open, ScreenChild};

const REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE_IFACE: &str = "org.a11y.atspi.Accessible";
const COMPONENT_IFACE: &str = "org.a11y.atspi.Component";
const ACTION_IFACE: &str = "org.a11y.atspi.Action";
const TEXT_IFACE: &str = "org.a11y.atspi.Text";
const EDITABLE_TEXT_IFACE: &str = "org.a11y.atspi.EditableText";

/// Upper bounds for walking a single window's accessibility tree.
const WALK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_NODES: usize = 500;
const MAX_DEPTH: usize = 24;
const MAX_VALUE_CHARS: usize = 160;
const MAX_READ_BYTES: usize = 16 * 1024;

// Standard AT-SPI2 state bit positions (atspi-constants.h).
const STATE_CHECKED: u32 = 4;
const STATE_DEFUNCT: u32 = 6;
const STATE_EDITABLE: u32 = 7;
const STATE_ENABLED: u32 = 8;
const STATE_EXPANDED: u32 = 10;
const STATE_FOCUSED: u32 = 12;
const STATE_PRESSED: u32 = 20;
const STATE_SELECTED: u32 = 23;
const STATE_SENSITIVE: u32 = 24;
const STATE_SHOWING: u32 = 25;
const STATE_VISIBLE: u32 = 30;

// Standard AT-SPI2 role codes (atspi-constants.h).
const ROLE_CHECK_BOX: u32 = 7;
const ROLE_CHECK_MENU_ITEM: u32 = 8;
const ROLE_COMBO_BOX: u32 = 11;
const ROLE_FRAME: u32 = 23;
const ROLE_LABEL: u32 = 29;
const ROLE_LIST_ITEM: u32 = 32;
const ROLE_MENU: u32 = 33;
const ROLE_MENU_ITEM: u32 = 35;
const ROLE_PAGE_TAB: u32 = 37;
const ROLE_PASSWORD_TEXT: u32 = 40;
const ROLE_PUSH_BUTTON: u32 = 43;
const ROLE_RADIO_BUTTON: u32 = 44;
const ROLE_RADIO_MENU_ITEM: u32 = 45;
const ROLE_SLIDER: u32 = 51;
const ROLE_SPIN_BUTTON: u32 = 52;
const ROLE_TEXT: u32 = 61;
const ROLE_TOGGLE_BUTTON: u32 = 62;
const ROLE_WINDOW: u32 = 69;
const ROLE_PARAGRAPH: u32 = 73;
const ROLE_APPLICATION: u32 = 75;
const ROLE_ENTRY: u32 = 79;
const ROLE_HEADING: u32 = 83;
const ROLE_LINK: u32 = 88;
const ROLE_TREE_ITEM: u32 = 91;
const ROLE_DOCUMENT_WEB: u32 = 95;
const ROLE_STATIC: u32 = 116;

/// Cached entries from the latest `controls` scan on this screen.
#[derive(Default)]
pub(crate) struct A11yCache {
    entries: Vec<CachedControl>,
}

#[derive(Clone)]
struct CachedControl {
    control: Control,
    bus: String,
    path: OwnedObjectPath,
    enabled: bool,
    has_action: bool,
    has_editable: bool,
}

impl ScreenChild {
    pub(crate) async fn list_controls(
        &self,
        find: Option<String>,
        role: Option<String>,
    ) -> Result<Option<Vec<Control>>, ScreenError> {
        let Some(entries) = self.scan_controls().await? else {
            return Ok(None);
        };
        if let Ok(mut cache) = self.a11y.lock() {
            cache.entries = entries.clone();
        }
        let find_lc = find.as_deref().map(str::to_lowercase);
        let role_lc = role.as_deref().map(str::to_lowercase);
        let filtered = entries
            .into_iter()
            .map(|e| e.control)
            .filter(|c| {
                let matches_role = role_lc
                    .as_deref()
                    .is_none_or(|r| c.role.to_lowercase().contains(r));
                let matches_find = find_lc.as_deref().is_none_or(|q| {
                    c.name.to_lowercase().contains(q)
                        || c.value
                            .as_deref()
                            .is_some_and(|v| v.to_lowercase().contains(q))
                });
                matches_role && matches_find
            })
            .collect();
        Ok(Some(filtered))
    }

    pub(crate) async fn read_screen_text(&self) -> Result<Option<String>, ScreenError> {
        let Some((conn, app_bus, app_path)) = self.front_accessible().await? else {
            return Ok(None);
        };
        let lines = timeout(WALK_TIMEOUT, collect_text(&conn, app_bus, app_path))
            .await
            .unwrap_or_default();
        if lines.is_empty() {
            return Ok(None);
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
        Ok(Some(out))
    }

    pub(crate) async fn press_a11y_control(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> Result<PressedControl, ScreenError> {
        let chosen = match target {
            ControlTarget::Id(id) => {
                let cached = self
                    .a11y
                    .lock()
                    .ok()
                    .and_then(|c| c.entries.iter().find(|e| e.control.id == id).cloned());
                match cached {
                    Some(entry) => entry,
                    None => {
                        return Err(ScreenError(format!(
                            "no control #{id} in the last `controls` listing; call `controls` first"
                        )));
                    }
                }
            }
            ControlTarget::Name(query) => {
                let Some(entries) = self.scan_controls().await? else {
                    return Err(ScreenError(
                        "the front app exposes no accessibility controls; use `click` or `type`"
                            .to_owned(),
                    ));
                };
                if let Ok(mut cache) = self.a11y.lock() {
                    cache.entries = entries.clone();
                }
                match_by_name(&entries, &query)?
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
            return Err(ScreenError(format!(
                "refusing to fill password/secret field #{} ({:?}); ask the user to enter it",
                chosen.control.id, chosen.control.name
            )));
        }

        let conn = self.connect_a11y().await?;

        if let Some(new_text) = text {
            let mut set_via_a11y = false;
            if chosen.has_editable
                && let Some(conn) = &conn
                && set_editable_text(conn, &chosen.bus, &chosen.path, &new_text).await
            {
                set_via_a11y = true;
            }
            if !set_via_a11y {
                let Some(at) = chosen.control.center else {
                    return Err(ScreenError(format!(
                        "couldn't fill control #{} ({:?}): it isn't editable over AT-SPI and has no screen bounds",
                        chosen.control.id, chosen.control.name
                    )));
                };
                self.act_and_settle(
                    Action::Click {
                        at,
                        button: Button::Left,
                        count: 1,
                    },
                    &Open,
                )
                .await?;
                self.act_and_settle(Action::Key("ctrl+a".to_owned()), &Open)
                    .await?;
                self.act_and_settle(Action::Key("BackSpace".to_owned()), &Open)
                    .await?;
                if !new_text.is_empty() {
                    self.act_and_settle(Action::Type(new_text.clone()), &Open)
                        .await?;
                }
            }
            if enter {
                self.act_and_settle(Action::Key("Return".to_owned()), &Open)
                    .await?;
            } else {
                let _ = self.settled(&Open).await;
            }
            let via = if set_via_a11y {
                "via AT-SPI"
            } else {
                "via click and typing"
            };
            let suffix = if enter { " and pressed Return" } else { "" };
            return Ok(PressedControl {
                summary: format!(
                    "Filled {} {:?} (#{}, {} chars) {via}{suffix}.",
                    chosen.control.role,
                    chosen.control.name,
                    chosen.control.id,
                    new_text.chars().count()
                ),
            });
        }

        // Press action (no text fill).
        let mut pressed_via_a11y = false;
        if chosen.has_action
            && let Some(conn) = &conn
            && do_action_zero(conn, &chosen.bus, &chosen.path).await
        {
            pressed_via_a11y = true;
        }
        if !pressed_via_a11y {
            let Some(at) = chosen.control.center else {
                return Err(ScreenError(format!(
                    "control #{} ({} {:?}) has no AT-SPI action and no screen bounds to click",
                    chosen.control.id, chosen.control.role, chosen.control.name
                )));
            };
            self.act_and_settle(
                Action::Click {
                    at,
                    button: Button::Left,
                    count: 1,
                },
                &Open,
            )
            .await?;
            return Ok(PressedControl {
                summary: format!(
                    "Clicked {} {:?} (#{}) at ({}, {}).",
                    chosen.control.role, chosen.control.name, chosen.control.id, at.x, at.y
                ),
            });
        }
        let _ = self.settled(&Open).await;
        Ok(PressedControl {
            summary: format!(
                "Pressed {} {:?} (#{}) via AT-SPI.",
                chosen.control.role, chosen.control.name, chosen.control.id
            ),
        })
    }

    async fn connect_a11y(&self) -> Result<Option<Connection>, ScreenError> {
        let bus = self.ensure_bus().await;
        let Some(addr) = bus.a11y_address.as_deref() else {
            return Ok(None);
        };
        match zbus::connection::Builder::address(addr).build().await {
            Ok(conn) => Ok(Some(conn)),
            Err(_) => Ok(None),
        }
    }

    /// Finds the AT-SPI application node matching the front window's PID.
    async fn front_accessible(
        &self,
    ) -> Result<Option<(Connection, String, OwnedObjectPath)>, ScreenError> {
        let front_pid = self.status().await?.front;
        let Some(conn) = self.connect_a11y().await? else {
            return Ok(None);
        };
        let Ok(children) = get_children(&conn, REGISTRY_DEST, ROOT_PATH).await else {
            return Ok(None);
        };
        if children.is_empty() {
            return Ok(None);
        }
        if let Some(target_pid) = front_pid {
            for (bus_name, path) in &children {
                if connection_pid(&conn, bus_name).await == Some(target_pid) {
                    return Ok(Some((conn, bus_name.clone(), path.clone())));
                }
            }
            // Fallback: a child process (e.g. renderer or portal) whose parent is `target_pid`.
            for (bus_name, path) in &children {
                if let Some(pid) = connection_pid(&conn, bus_name).await
                    && parent_pid(pid) == Some(target_pid)
                {
                    return Ok(Some((conn, bus_name.clone(), path.clone())));
                }
            }
        }
        // If only one accessible app is registered on this isolated screen, use it.
        if children.len() == 1
            && let Some((bus_name, path)) = children.into_iter().next()
        {
            return Ok(Some((conn, bus_name, path)));
        }
        Ok(None)
    }

    async fn scan_controls(&self) -> Result<Option<Vec<CachedControl>>, ScreenError> {
        let Some((conn, app_bus, app_path)) = self.front_accessible().await? else {
            return Ok(None);
        };
        let found = timeout(WALK_TIMEOUT, collect_controls(&conn, app_bus, app_path))
            .await
            .unwrap_or_default();
        Ok(Some(found))
    }
}

async fn collect_controls(
    conn: &Connection,
    root_bus: String,
    root_path: OwnedObjectPath,
) -> Vec<CachedControl> {
    let mut out = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((root_bus, root_path, 0usize));
    let mut visited = 0usize;

    while let Some((bus, path, depth)) = queue.pop_front() {
        if visited >= MAX_NODES || depth > MAX_DEPTH {
            break;
        }
        visited += 1;

        let Ok(role) = get_role(conn, &bus, path.as_str()).await else {
            continue;
        };
        let states = get_states(conn, &bus, path.as_str())
            .await
            .unwrap_or_default();
        if has_state(&states, STATE_DEFUNCT) {
            continue;
        }
        let is_container = matches!(
            role,
            ROLE_APPLICATION | ROLE_FRAME | ROLE_WINDOW | ROLE_DOCUMENT_WEB
        );
        if depth > 1
            && !is_container
            && !has_state(&states, STATE_SHOWING)
            && !has_state(&states, STATE_VISIBLE)
        {
            continue;
        }

        let ifaces = get_interfaces(conn, &bus, path.as_str())
            .await
            .unwrap_or_default();
        let has_action = ifaces.iter().any(|i| i == ACTION_IFACE);
        let has_editable = ifaces.iter().any(|i| i == EDITABLE_TEXT_IFACE);
        let has_text = ifaces.iter().any(|i| i == TEXT_IFACE);
        let has_component = ifaces.iter().any(|i| i == COMPONENT_IFACE);

        let name = get_name(conn, &bus, path.as_str())
            .await
            .unwrap_or_default();
        let is_non_interactive_text = matches!(
            role,
            ROLE_LABEL | ROLE_STATIC | ROLE_PARAGRAPH | ROLE_HEADING
        );
        let editable = has_editable || has_state(&states, STATE_EDITABLE);
        let interactive = is_interactive_role(role)
            || editable
            || (has_action && !is_container && !is_non_interactive_text && !name.trim().is_empty());

        if interactive && (depth > 0) {
            let secret = is_secret_control(role, &name);
            let value = if has_text && !secret && is_value_role(role, editable) {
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
            let enabled = has_state(&states, STATE_ENABLED) || has_state(&states, STATE_SENSITIVE);
            let mut state_labels = Vec::new();
            if has_state(&states, STATE_FOCUSED) {
                state_labels.push("focused".to_owned());
            }
            if has_state(&states, STATE_CHECKED) {
                state_labels.push("checked".to_owned());
            }
            if has_state(&states, STATE_SELECTED) {
                state_labels.push("selected".to_owned());
            }
            if has_state(&states, STATE_EXPANDED) {
                state_labels.push("expanded".to_owned());
            }
            if has_state(&states, STATE_PRESSED) {
                state_labels.push("pressed".to_owned());
            }
            if editable {
                state_labels.push("editable".to_owned());
            }
            if !enabled {
                state_labels.push("disabled".to_owned());
            }
            if secret {
                state_labels.push("secret".to_owned());
            }

            // Skip nameless, valueless, non-editable noise nodes.
            if !name.trim().is_empty() || value.is_some() || editable || secret {
                let id = u32::try_from(out.len() + 1).unwrap_or(u32::MAX);
                out.push(CachedControl {
                    control: Control {
                        id,
                        role: role_name(role).to_owned(),
                        name: name.trim().to_owned(),
                        value,
                        center,
                        states: state_labels,
                        secret,
                    },
                    bus: bus.clone(),
                    path: path.clone(),
                    enabled,
                    has_action,
                    has_editable,
                });
            }
        }

        if let Ok(children) = get_children(conn, &bus, path.as_str()).await {
            for (cbus, cpath) in children {
                let target_bus = if cbus.is_empty() { bus.clone() } else { cbus };
                queue.push_back((target_bus, cpath, depth + 1));
            }
        }
    }
    out
}

async fn collect_text(
    conn: &Connection,
    root_bus: String,
    root_path: OwnedObjectPath,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((root_bus, root_path, 0usize));
    let mut visited = 0usize;

    while let Some((bus, path, depth)) = queue.pop_front() {
        if visited >= MAX_NODES || depth > MAX_DEPTH {
            break;
        }
        visited += 1;

        let Ok(role) = get_role(conn, &bus, path.as_str()).await else {
            continue;
        };
        let states = get_states(conn, &bus, path.as_str())
            .await
            .unwrap_or_default();
        if has_state(&states, STATE_DEFUNCT) {
            continue;
        }
        let is_container = matches!(
            role,
            ROLE_APPLICATION | ROLE_FRAME | ROLE_WINDOW | ROLE_DOCUMENT_WEB
        );
        if depth > 1
            && !is_container
            && !has_state(&states, STATE_SHOWING)
            && !has_state(&states, STATE_VISIBLE)
        {
            continue;
        }

        let name = get_name(conn, &bus, path.as_str())
            .await
            .unwrap_or_default();
        if is_secret_control(role, &name) {
            continue;
        }

        let ifaces = get_interfaces(conn, &bus, path.as_str())
            .await
            .unwrap_or_default();
        let text = if ifaces.iter().any(|i| i == TEXT_IFACE) {
            get_text(conn, &bus, path.as_str())
                .await
                .ok()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
        } else if is_text_role(role) {
            let trimmed = name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        } else {
            None
        };

        if let Some(piece) = text
            && lines.last().map(String::as_str) != Some(piece.as_str())
        {
            lines.push(piece);
        }

        if let Ok(children) = get_children(conn, &bus, path.as_str()).await {
            for (cbus, cpath) in children {
                let target_bus = if cbus.is_empty() { bus.clone() } else { cbus };
                queue.push_back((target_bus, cpath, depth + 1));
            }
        }
    }
    lines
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
        [] => Err(ScreenError(format!(
            "no control matching {query:?}; call `controls` to see what is on screen"
        ))),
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

async fn proxy_no_cache<'a>(
    conn: &'a Connection,
    dest: &'a str,
    path: &'a str,
    iface: &'a str,
) -> zbus::Result<Proxy<'a>> {
    ProxyBuilder::new(conn)
        .destination(dest)
        .path(path)
        .interface(iface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn get_children(
    conn: &Connection,
    dest: &str,
    path: &str,
) -> zbus::Result<Vec<(String, OwnedObjectPath)>> {
    let proxy = proxy_no_cache(conn, dest, path, ACCESSIBLE_IFACE).await?;
    proxy.call("GetChildren", &()).await
}

async fn get_name(conn: &Connection, dest: &str, path: &str) -> zbus::Result<String> {
    let proxy = proxy_no_cache(conn, dest, path, ACCESSIBLE_IFACE).await?;
    proxy.get_property("Name").await
}

async fn get_role(conn: &Connection, dest: &str, path: &str) -> zbus::Result<u32> {
    let proxy = proxy_no_cache(conn, dest, path, ACCESSIBLE_IFACE).await?;
    proxy.call("GetRole", &()).await
}

async fn get_states(conn: &Connection, dest: &str, path: &str) -> zbus::Result<Vec<u32>> {
    let proxy = proxy_no_cache(conn, dest, path, ACCESSIBLE_IFACE).await?;
    proxy.call("GetState", &()).await
}

async fn get_interfaces(conn: &Connection, dest: &str, path: &str) -> zbus::Result<Vec<String>> {
    let proxy = proxy_no_cache(conn, dest, path, ACCESSIBLE_IFACE).await?;
    proxy.call("GetInterfaces", &()).await
}

async fn get_text(conn: &Connection, dest: &str, path: &str) -> zbus::Result<String> {
    let proxy = proxy_no_cache(conn, dest, path, TEXT_IFACE).await?;
    proxy.call("GetText", &(0i32, -1i32)).await
}

async fn get_center(conn: &Connection, dest: &str, path: &str) -> Option<Point> {
    let proxy = proxy_no_cache(conn, dest, path, COMPONENT_IFACE)
        .await
        .ok()?;
    let (x, y, w, h): (i32, i32, i32, i32) = proxy.call("GetExtents", &(0u32)).await.ok()?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let cx = x.saturating_add(w / 2);
    let cy = y.saturating_add(h / 2);
    let (sw, sh) = SIZE;
    if cx < 0 || cy < 0 {
        return None;
    }
    let ux = u32::try_from(cx).ok()?;
    let uy = u32::try_from(cy).ok()?;
    (ux < sw && uy < sh).then_some(Point { x: ux, y: uy })
}

async fn do_action_zero(conn: &Connection, dest: &str, path: &OwnedObjectPath) -> bool {
    let Ok(proxy) = proxy_no_cache(conn, dest, path.as_str(), ACTION_IFACE).await else {
        return false;
    };
    proxy
        .call::<_, _, bool>("DoAction", &(0i32))
        .await
        .unwrap_or(false)
}

async fn set_editable_text(
    conn: &Connection,
    dest: &str,
    path: &OwnedObjectPath,
    text: &str,
) -> bool {
    let Ok(proxy) = proxy_no_cache(conn, dest, path.as_str(), EDITABLE_TEXT_IFACE).await else {
        return false;
    };
    proxy
        .call::<_, _, bool>("SetTextContents", &(text))
        .await
        .unwrap_or(false)
}

async fn connection_pid(conn: &Connection, bus_name: &str) -> Option<u32> {
    let proxy = proxy_no_cache(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await
    .ok()?;
    proxy
        .call("GetConnectionUnixProcessID", &(bus_name))
        .await
        .ok()
}

fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after) = stat.rsplit_once(')')?;
    after.split_whitespace().nth(1)?.parse().ok()
}

fn has_state(bits: &[u32], state: u32) -> bool {
    let idx = (state / 32) as usize;
    let mask = 1u32 << (state % 32);
    bits.get(idx).is_some_and(|word| word & mask != 0)
}

fn is_interactive_role(role: u32) -> bool {
    matches!(
        role,
        ROLE_CHECK_BOX
            | ROLE_CHECK_MENU_ITEM
            | ROLE_COMBO_BOX
            | ROLE_ENTRY
            | ROLE_LINK
            | ROLE_LIST_ITEM
            | ROLE_MENU
            | ROLE_MENU_ITEM
            | ROLE_PAGE_TAB
            | ROLE_PASSWORD_TEXT
            | ROLE_PUSH_BUTTON
            | ROLE_RADIO_BUTTON
            | ROLE_RADIO_MENU_ITEM
            | ROLE_SLIDER
            | ROLE_SPIN_BUTTON
            | ROLE_TEXT
            | ROLE_TOGGLE_BUTTON
            | ROLE_TREE_ITEM
    )
}

fn is_value_role(role: u32, editable: bool) -> bool {
    editable
        || matches!(
            role,
            ROLE_TEXT | ROLE_ENTRY | ROLE_SPIN_BUTTON | ROLE_COMBO_BOX
        )
}

fn is_text_role(role: u32) -> bool {
    matches!(
        role,
        ROLE_LABEL
            | ROLE_HEADING
            | ROLE_PARAGRAPH
            | ROLE_STATIC
            | ROLE_LINK
            | ROLE_PUSH_BUTTON
            | ROLE_MENU_ITEM
            | ROLE_LIST_ITEM
            | ROLE_TREE_ITEM
            | ROLE_PAGE_TAB
    )
}

fn is_secret_control(role: u32, name: &str) -> bool {
    if role == ROLE_PASSWORD_TEXT {
        return true;
    }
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
    let count = clean.chars().count();
    if count <= MAX_VALUE_CHARS {
        clean
    } else {
        let mut s: String = clean.chars().take(MAX_VALUE_CHARS).collect();
        s.push('…');
        s
    }
}

fn role_name(role: u32) -> &'static str {
    match role {
        ROLE_CHECK_BOX => "check box",
        ROLE_CHECK_MENU_ITEM => "check menu item",
        ROLE_COMBO_BOX => "combo box",
        ROLE_ENTRY => "entry",
        ROLE_HEADING => "heading",
        ROLE_LABEL => "label",
        ROLE_LINK => "link",
        ROLE_LIST_ITEM => "list item",
        ROLE_MENU => "menu",
        ROLE_MENU_ITEM => "menu item",
        ROLE_PAGE_TAB => "tab",
        ROLE_PARAGRAPH => "paragraph",
        ROLE_PASSWORD_TEXT => "password",
        ROLE_PUSH_BUTTON => "button",
        ROLE_RADIO_BUTTON => "radio button",
        ROLE_RADIO_MENU_ITEM => "radio menu item",
        ROLE_SLIDER => "slider",
        ROLE_SPIN_BUTTON => "spin button",
        ROLE_STATIC => "static",
        ROLE_TEXT => "text",
        ROLE_TOGGLE_BUTTON => "toggle button",
        ROLE_TREE_ITEM => "tree item",
        _ => "control",
    }
}
