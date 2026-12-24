//! The browser on a screen: a Chromium-family browser, started the first
//! time the agent opens a page, as an app on the screen like any other (so it
//! ends with the screen), with a fresh profile in the screen's own directory
//! or a saved one the user made, and a home of its own (deleted with it, so
//! none of the user's browser settings, certificates or caches are used),
//! extensions off, its password manager off (see `passwords`) and
//! accessibility on. A browser on a saved profile is
//! closed, not killed, at teardown, so that it writes its cookies.
//!
//! The daemon drives it over its DevTools pipe (see `devtools`). A page has
//! loaded when the browser says its `load` lifecycle event fired for that
//! very navigation (matched by its loader id, so a late event of the page
//! before can't count). Then the page is given two frames to paint, and the
//! screen time to show them. The window title is no signal: Chromium changes
//! it about 200 ms after the pixels, and a page has its title long before it
//! has loaded.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::DirBuilder;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use command_fds::{CommandFdExt, FdMapping};
use domain::profiles::ProfileName;
use ports::{InputGate, Launched, OpenedPage, ScreenError, WebPage};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout, timeout_at};

use domain::limits::{BROWSER, CHROMIUM_PROGRAMS as NAMES};

use crate::devtools::{CLOSED, DevTools, Event};
use crate::process::{Open, ScreenChild};

/// Where the user's own files and settings are, which the browser's home
/// stands in for.
pub(crate) const USERS_DIRS: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
];
/// How long a page may take to load before `open_url` stops waiting, and
/// before input that started its load does.
pub(crate) const LOAD_TIME: Duration = Duration::from_secs(20);
/// How long a browser that is slow to start may take to show its first
/// window, on top of the wait for any app's.
const FIRST_WINDOW_TIME: Duration = Duration::from_secs(30);
/// How long a browser on a saved profile may take to close at teardown,
/// writing its cookies, before it is killed.
const CLOSE_TIME: Duration = Duration::from_secs(5);
/// How long a loaded page may take to paint two frames.
pub(crate) const PAINT_TIME: Duration = Duration::from_secs(2);
/// The page the browser starts on. Not `about:blank`: on that, Chromium puts
/// the keyboard in the address bar, and it stays there through `open_url`,
/// so the agent's typing would go there and not to the page.
const START_PAGE: &str = "data:,";
/// Resolves once the page has painted, and then painted again.
pub(crate) const TWO_FRAMES: &str =
    "new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done())))";

/// The fd the browser inherits its saved profile's lock as.
const LOCK_FD: i32 = 5;

/// A saved profile to start the browser on, and its lock.
type Saved<'a> = (&'a ProfileName, &'a OwnedFd);

/// A running browser, and the tabs the agent's pages open in.
pub(crate) struct Browser {
    devtools: Arc<DevTools>,
    /// The tab normal pages open in.
    tab: Option<Tab>,
    /// The tab private pages open in, in a window of its own.
    private_tab: Option<Tab>,
    /// The tab most recently navigated or brought to front.
    active: Option<Tab>,
    /// Lazily attached page targets, keyed by targetId.
    attached: HashMap<String, Tab>,
    /// Open JavaScript dialogs by sessionId, tracked live from CDP events.
    dialogs: Arc<std::sync::Mutex<HashMap<String, JsDialog>>>,
    /// Crashed tabs (by sessionId or targetId), tracked live from CDP events.
    crashed: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Background task keeping `dialogs` and `crashed` up to date.
    watcher: tokio::task::JoinHandle<()>,
    /// The private windows' browser context: off the record, with cookies of
    /// its own, all gone with the browser.
    private: Option<String>,
    /// How many windows the screen had when the browser started, until its
    /// first window is on the screen.
    no_window_yet: Option<u64>,
    /// It runs on a saved profile.
    saved: bool,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

/// Why the active browser tab cannot currently answer CDP accessibility calls.
#[derive(Clone, Debug)]
pub(crate) enum TabBlock {
    Dialog(JsDialog),
    Crashed,
}

impl TabBlock {
    pub(crate) fn agent_message(&self) -> String {
        match self {
            Self::Dialog(dialog) => dialog.agent_message(),
            Self::Crashed => "The active browser tab crashed (Aw, Snap!); call open_url to reload \
                 or navigate to another page."
                .to_owned(),
        }
    }
}

/// An open JavaScript modal dialog (`alert`, `confirm`, `prompt`, `beforeunload`).
#[derive(Clone, Debug)]
pub(crate) struct JsDialog {
    pub(crate) kind: String,
    pub(crate) message: String,
}

impl JsDialog {
    pub(crate) fn agent_message(&self) -> String {
        if self.message.is_empty() {
            format!(
                "A JavaScript {} dialog is open; dismiss it with key Return or Escape \
                 (or click its button on the screenshot).",
                self.kind
            )
        } else {
            format!(
                "A JavaScript {} dialog is open ({:?}); dismiss it with key Return or Escape \
                 (or click its button on the screenshot).",
                self.kind, self.message
            )
        }
    }
}

/// A page target, and the DevTools session attached to it. The target's id
/// is also its main frame's.
#[derive(Clone)]
pub(crate) struct Tab {
    pub(crate) target: String,
    pub(crate) session: String,
}

/// A page target, as `Target.getTargets` lists it.
struct Page {
    target: String,
    context: String,
    url: String,
}

impl ScreenChild {
    /// Opens `page`, unless `gate` says the call was stopped by the time the
    /// browser is ready for it.
    pub(crate) async fn open_web_page(
        &self,
        page: WebPage,
        gate: &dyn InputGate,
    ) -> Result<OpenedPage, ScreenError> {
        let mut running = self.browser.lock().await;
        let profile = match (&page.profile, &page.lock) {
            (None, _) => None,
            (Some(name), Some(lock)) => Some((name, lock.as_ref())),
            (Some(name), None) => {
                return Err(ScreenError(format!("profile {name} isn't locked")));
            }
        };
        let (tab, on_start_page) = match self.tab_in(&mut running, page.private, profile).await {
            // It exited as this call began, as when the agent has just
            // closed its last window: start it again.
            Err(_) if running.as_ref().is_some_and(|b| b.devtools.closed()) => {
                self.tab_in(&mut running, page.private, profile).await?
            }
            other => other?,
        };
        let Some(browser) = running.as_mut() else {
            return Err(ScreenError("the browser has exited".to_owned()));
        };
        if gate.stopped() {
            return Err(ScreenError("the call was stopped".to_owned()));
        }
        browser.active = Some(tab.clone());
        self.clear_a11y_cache();
        let before_nav = self.status().await?.commits;
        let opened = browser.navigate(&tab, &page.url).await?;
        self.clear_a11y_cache();
        if on_start_page && browser.tab_block(&tab).is_none() {
            // The history holds only pages the agent opened: Back can't
            // lead to the start page.
            let _ = browser
                .devtools
                .call_within(
                    Duration::from_secs(1),
                    "Page.resetNavigationHistory",
                    json!({}),
                    Some(&tab.session),
                )
                .await;
        }
        if let Some(before) = browser.no_window_yet.take() {
            // A browser's first start from a cold disk can take half a
            // minute to show its window; the page is on the screen only then.
            let start = Instant::now();
            while self.status().await?.windows <= before && start.elapsed() < FIRST_WINDOW_TIME {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        self.settled_since(before_nav, &Open).await?;
        Ok(opened)
    }

    /// The tab `private` or normal pages open in, in the running browser,
    /// which is started first on `profile` (with its lock) if it isn't
    /// running; and whether it shows the start page.
    async fn tab_in(
        &self,
        running: &mut Option<Browser>,
        private: bool,
        profile: Option<Saved<'_>>,
    ) -> Result<(Tab, bool), ScreenError> {
        if running.as_ref().is_some_and(|b| b.devtools.closed()) {
            *running = None;
        }
        let browser = match running {
            Some(browser) => browser,
            None => running.insert(self.start_browser(profile).await?),
        };
        browser.tab(private).await
    }

    async fn start_browser(&self, saved: Option<Saved<'_>>) -> Result<Browser, ScreenError> {
        let program = self.browser_program()?;
        let shown = program.to_string_lossy().into_owned();
        let (profile, lock) = match saved {
            None => (self.dir.join("browser"), None),
            Some((name, lock)) => (self.saved_profile(name)?, Some(lock)),
        };
        // A home of its own too: Chromium keeps some things there whatever
        // its profile, like the certificates in ~/.pki.
        let home = self.dir.join("browser-home");
        for dir in [&profile, &home] {
            match DirBuilder::new().mode(0o700).create(dir) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                    return Err(ScreenError(format!(
                        "can't make the browser's {}: {e}",
                        dir.display()
                    )));
                }
                _ => {}
            }
        }
        // Before it starts, so it never offers or fills a saved password.
        crate::passwords::turn_off(&profile).map_err(|e| {
            ScreenError(format!(
                "can't turn off the browser's password manager in {}: {e}",
                profile.display()
            ))
        })?;
        let (devtools, ends) = DevTools::open()?;
        let mut fds = vec![
            FdMapping {
                parent_fd: ends.commands,
                child_fd: 3,
            },
            FdMapping {
                parent_fd: ends.replies,
                child_fd: 4,
            },
        ];
        // The saved profile's lock: held while the browser runs, even if the
        // daemon dies first.
        if let Some(lock) = lock {
            let copy = lock.try_clone().map_err(|e| {
                ScreenError(format!("can't hand the browser its profile's lock: {e}"))
            })?;
            fds.push(FdMapping {
                parent_fd: copy,
                child_fd: LOCK_FD,
            });
        }
        let mut profile_arg = OsString::from("--user-data-dir=");
        profile_arg.push(&profile);

        let _ = self.ensure_bus().await;
        let mut command = self.app_command(&program, &[])?;
        command.env("HOME", &home);
        for name in USERS_DIRS {
            command.env_remove(name);
        }
        command
            .arg(profile_arg)
            .args([
                "--remote-debugging-pipe",
                // No extension opens pages of its own, even one the system's
                // browser command loads everywhere.
                "--disable-extensions",
                // Pages show to accessibility tools.
                "--force-renderer-accessibility",
                "--ozone-platform=wayland",
                "--no-first-run",
                "--no-default-browser-check",
                "--password-store=basic",
            ])
            // Every request through the daemon's proxy, which keeps to the
            // user's site limits: pages on this machine too, and nothing on
            // QUIC or WebRTC's UDP, which would go around it.
            .arg(format!("--proxy-server=http://{}", self.proxy))
            .args([
                "--proxy-bypass-list=<-loopback>",
                "--disable-quic",
                "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
                START_PAGE,
            ])
            .fd_mappings(fds)
            .map_err(|e| ScreenError(format!("can't hand the browser its pipe: {e}")))?;
        let before = self.status().await?.windows;
        match self.run_app(command, BROWSER).await {
            Ok(launched @ (Launched::Window { .. } | Launched::NoWindow { .. })) => {
                let devtools = Arc::new(devtools);
                let dialogs = Arc::new(std::sync::Mutex::new(HashMap::new()));
                let crashed = Arc::new(std::sync::Mutex::new(HashSet::new()));
                let watcher = spawn_event_watcher(&devtools, &dialogs, &crashed);
                Ok(Browser {
                    devtools,
                    tab: None,
                    private_tab: None,
                    active: None,
                    attached: HashMap::new(),
                    dialogs,
                    crashed,
                    watcher,
                    private: None,
                    no_window_yet: matches!(launched, Launched::NoWindow { .. }).then_some(before),
                    saved: saved.is_some(),
                })
            }
            Ok(Launched::PasswordManager) => Err(ScreenError(format!(
                "the browser {shown}'s window was refused as a password manager's"
            ))),
            Ok(Launched::Exited { status, output, .. }) => Err(ScreenError(format!(
                "the browser {shown} exited ({status}) before it opened a window: {output}"
            ))),
            Err(e) => Err(ScreenError(format!("can't start the browser {shown}: {e}"))),
        }
    }

    /// The folder of the saved profile `name`, which the user made.
    fn saved_profile(&self, name: &ProfileName) -> Result<PathBuf, ScreenError> {
        let folder = self
            .profiles
            .as_ref()
            .map(|dir| dir.join(name.as_str()))
            .filter(|folder| std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()));
        folder.ok_or_else(|| ScreenError(format!("there is no profile {name}")))
    }

    /// Closes the browser if it runs on a saved profile, as a user closes
    /// it, so that it writes its cookies; waits a while for it to exit.
    pub(crate) async fn close_saved_browser(&self) {
        let Ok(running) = timeout(CLOSE_TIME, self.browser.lock()).await else {
            return;
        };
        let Some(browser) = running.as_ref().filter(|b| b.saved && !b.devtools.closed()) else {
            return;
        };
        let deadline = Instant::now() + CLOSE_TIME;
        // It may exit before it answers.
        let _ = timeout_at(
            deadline,
            browser.devtools.call("Browser.close", json!({}), None),
        )
        .await;
        while !browser.devtools.closed() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The browser the daemon was told to start, or else the first
    /// Chromium-family browser on `PATH`.
    fn browser_program(&self) -> Result<PathBuf, ScreenError> {
        if let Some(given) = &self.browser_program {
            return Ok(given.clone());
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        NAMES
            .iter()
            .find_map(|name| {
                std::env::split_paths(&path)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join(name))
                    .find(|p| {
                        p.metadata()
                            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                    })
            })
            .ok_or_else(|| {
                ScreenError(format!(
                    "no browser is installed: install Chromium, or set HYPR_COMPUTER_BROWSER \
                     to a Chromium-family browser for the daemon (looked for {} on PATH)",
                    NAMES.join(", ")
                ))
            })
    }
}

impl Browser {
    /// Its DevTools pipe and the attached tabs in it, if it is still running
    /// and has any.
    pub(crate) fn tabs(&self) -> Option<(Arc<DevTools>, Vec<Tab>)> {
        let mut seen = HashSet::new();
        let mut tabs = Vec::new();
        for tab in self
            .active
            .iter()
            .chain(&self.tab)
            .chain(&self.private_tab)
            .chain(self.attached.values())
        {
            if seen.insert(tab.session.as_str()) {
                tabs.push(tab.clone());
            }
        }
        (!self.devtools.closed() && !tabs.is_empty()).then(|| (self.devtools.clone(), tabs))
    }

    /// Its DevTools pipe and the last known active tab, if still running.
    pub(crate) fn active_tab(&self) -> Option<(Arc<DevTools>, Tab)> {
        if self.devtools.closed() {
            return None;
        }
        let tab = self
            .active
            .as_ref()
            .or(self.tab.as_ref())
            .or(self.private_tab.as_ref())?;
        Some((self.devtools.clone(), tab.clone()))
    }

    /// The open JavaScript dialog on `session`, if one is currently open.
    pub(crate) fn open_dialog(&self, session: &str) -> Option<JsDialog> {
        self.dialogs
            .lock()
            .ok()
            .and_then(|map| map.get(session).cloned())
    }

    /// Whether `tab`'s renderer has crashed.
    pub(crate) fn is_crashed(&self, tab: &Tab) -> bool {
        self.crashed
            .lock()
            .ok()
            .is_some_and(|set| set.contains(&tab.session) || set.contains(&tab.target))
    }

    /// Any blocking condition (open JS dialog or crashed renderer) on `tab`.
    pub(crate) fn tab_block(&self, tab: &Tab) -> Option<TabBlock> {
        if self.is_crashed(tab) {
            return Some(TabBlock::Crashed);
        }
        self.open_dialog(&tab.session).map(TabBlock::Dialog)
    }

    /// Clears crashed state for `tab` before a fresh navigation.
    fn clear_crashed(&self, tab: &Tab) {
        if let Ok(mut set) = self.crashed.lock() {
            set.remove(&tab.session);
            set.remove(&tab.target);
        }
    }

    /// Discovers the currently focused/visible page target across all open
    /// tabs/windows, lazily attaching to newly opened page targets and pruning
    /// closed ones. Returns the active tab and any blocking condition on it.
    pub(crate) async fn sync_active_tab(
        &mut self,
    ) -> Option<(Arc<DevTools>, Tab, Option<TabBlock>)> {
        if self.devtools.closed() {
            return None;
        }
        // Let any already-delivered CDP events (such as dialog open/close or
        // crash notices) land in `self.dialogs` / `self.crashed` first.
        tokio::task::yield_now().await;
        let Ok(pages) = self.pages().await else {
            let (devtools, tab) = self.active_tab()?;
            let block = self.tab_block(&tab);
            return Some((devtools, tab, block));
        };
        let live_ids: HashSet<&str> = pages.iter().map(|p| p.target.as_str()).collect();
        let mut gone_keys = Vec::new();
        self.attached.retain(|target_id, tab| {
            let alive = live_ids.contains(target_id.as_str());
            if !alive {
                gone_keys.push(tab.session.clone());
                gone_keys.push(tab.target.clone());
            }
            alive
        });
        if !gone_keys.is_empty() {
            if let Ok(mut dialogs) = self.dialogs.lock() {
                for key in &gone_keys {
                    dialogs.remove(key);
                }
            }
            if let Ok(mut crashed) = self.crashed.lock() {
                for key in &gone_keys {
                    crashed.remove(key);
                }
            }
        }
        if self
            .active
            .as_ref()
            .is_some_and(|t| !live_ids.contains(t.target.as_str()))
        {
            self.active = None;
        }
        if self
            .tab
            .as_ref()
            .is_some_and(|t| !live_ids.contains(t.target.as_str()))
        {
            self.tab = None;
        }
        if self
            .private_tab
            .as_ref()
            .is_some_and(|t| !live_ids.contains(t.target.as_str()))
        {
            self.private_tab = None;
        }

        for page in &pages {
            if !self.attached.contains_key(&page.target) {
                let _ = self.attach_lenient(page.target.clone()).await;
            }
        }
        let tabs: Vec<Tab> = pages
            .iter()
            .filter_map(|p| self.attached.get(&p.target).cloned())
            .collect();
        if tabs.is_empty() {
            return None;
        }
        if tabs.len() == 1 {
            let tab = tabs[0].clone();
            self.active = Some(tab.clone());
            let block = self.tab_block(&tab);
            return Some((self.devtools.clone(), tab, block));
        }

        // Multiple tabs/windows exist: probe visibility and focus in parallel,
        // skipping tabs that have a JS dialog open or a crashed renderer.
        let mut set = tokio::task::JoinSet::new();
        let mut states = vec![(false, false, false); tabs.len()];
        for (idx, tab) in tabs.iter().enumerate() {
            if self.tab_block(tab).is_some() {
                states[idx] = (false, false, true);
                continue;
            }
            let devtools = self.devtools.clone();
            let session = tab.session.clone();
            set.spawn(async move {
                let reply = devtools
                    .call_within(
                        Duration::from_millis(250),
                        "Runtime.evaluate",
                        json!({
                            "expression": "([document.visibilityState === 'visible', document.hasFocus()])",
                            "returnByValue": true
                        }),
                        Some(&session),
                    )
                    .await;
                let (visible, focused) = reply
                    .ok()
                    .flatten()
                    .and_then(|v| v["result"]["value"].as_array().cloned())
                    .map(|arr| {
                        (
                            arr.first().and_then(Value::as_bool).unwrap_or(false),
                            arr.get(1).and_then(Value::as_bool).unwrap_or(false),
                        )
                    })
                    .unwrap_or((false, false));
                (idx, visible, focused)
            });
        }
        while let Some(res) = set.join_next().await {
            if let Ok((idx, visible, focused)) = res
                && let Some(slot) = states.get_mut(idx)
            {
                slot.0 = visible;
                slot.1 = focused;
            }
        }
        // Re-check blocks in case a freshly attached tab just emitted one.
        for (idx, tab) in tabs.iter().enumerate() {
            if self.tab_block(tab).is_some()
                && let Some(slot) = states.get_mut(idx)
            {
                slot.2 = true;
            }
        }

        let prev_target = self.active.as_ref().map(|t| t.target.as_str());
        let pick_matching = |pred: &dyn Fn(&(bool, bool, bool)) -> bool| -> Option<usize> {
            let matching: Vec<usize> = states
                .iter()
                .enumerate()
                .filter(|(_, st)| pred(st))
                .map(|(i, _)| i)
                .collect();
            if matching.is_empty() {
                return None;
            }
            if let Some(prev) = prev_target
                && let Some(&idx) = matching.iter().find(|&&i| tabs[i].target == prev)
            {
                return Some(idx);
            }
            matching.first().copied()
        };

        let chosen_idx = pick_matching(&|&(vis, foc, _)| vis && foc)
            .or_else(|| pick_matching(&|&(_, _, blocked)| blocked))
            .or_else(|| pick_matching(&|&(vis, _, _)| vis))
            .or_else(|| prev_target.and_then(|prev| tabs.iter().position(|t| t.target == prev)))
            .unwrap_or(0);
        let chosen = tabs[chosen_idx].clone();
        self.active = Some(chosen.clone());
        let block = self.tab_block(&chosen);
        Some((self.devtools.clone(), chosen, block))
    }

    /// The tab `private` or normal pages open in: the last one, if it is
    /// still there, or else another of the browser's normal pages, or else a
    /// new window. And whether it shows the start page.
    async fn tab(&mut self, private: bool) -> Result<(Tab, bool), ScreenError> {
        let context = match (private, &self.private) {
            (false, _) => None,
            (true, Some(context)) => Some(context.clone()),
            (true, None) => {
                let created = self
                    .devtools
                    .call("Target.createBrowserContext", json!({}), None)
                    .await?;
                let context = string(&created, "browserContextId")?;
                self.private = Some(context.clone());
                Some(context)
            }
        };
        let pages: Vec<Page> = self
            .pages()
            .await?
            .into_iter()
            .filter(|p| match &context {
                Some(private) => p.context == *private,
                None => self.private.as_ref() != Some(&p.context),
            })
            .collect();
        let last = if private {
            &self.private_tab
        } else {
            &self.tab
        };
        let found = match last {
            Some(tab) => pages.iter().find(|p| p.target == tab.target),
            None => None,
        };
        if let (Some(tab), Some(page)) = (last, found) {
            return Ok((tab.clone(), page.url == START_PAGE));
        }
        let target = match (pages.first(), &context) {
            (Some(page), None) => page.target.clone(),
            _ => {
                let mut params = json!({"url": START_PAGE, "newWindow": true});
                if let Some(context) = &context {
                    params["browserContextId"] = json!(context);
                }
                let created = self
                    .devtools
                    .call("Target.createTarget", params, None)
                    .await?;
                string(&created, "targetId")?
            }
        };
        let on_start_page = pages
            .iter()
            .find(|p| p.target == target)
            .is_none_or(|p| p.url == START_PAGE);
        let tab = self.attach(target).await?;
        *(if private {
            &mut self.private_tab
        } else {
            &mut self.tab
        }) = Some(tab.clone());
        Ok((tab, on_start_page))
    }

    /// The browser's pages, in every window.
    async fn pages(&self) -> Result<Vec<Page>, ScreenError> {
        let targets = self
            .devtools
            .call("Target.getTargets", json!({}), None)
            .await?;
        let field = |t: &Value, name: &str| t[name].as_str().unwrap_or_default().to_owned();
        Ok(targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page")
            .map(|t| Page {
                target: field(t, "targetId"),
                context: field(t, "browserContextId"),
                url: field(t, "url"),
            })
            .collect())
    }

    /// A session on `target` that reports its lifecycle events. Reuses an
    /// existing attached session for `target` when already attached.
    async fn attach(&mut self, target: String) -> Result<Tab, ScreenError> {
        if let Some(existing) = self.attached.get(&target) {
            return Ok(existing.clone());
        }
        let attached = self
            .devtools
            .call(
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
                None,
            )
            .await?;
        let session = string(&attached, "sessionId")?;
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Page.setLifecycleEventsEnabled", json!({"enabled": true})),
        ] {
            self.devtools.call(method, params, Some(&session)).await?;
        }
        // So a crash of its page is reported (see `navigation`); a browser
        // without it just doesn't report one.
        let _ = self
            .devtools
            .call("Inspector.enable", json!({}), Some(&session))
            .await;
        let tab = Tab {
            target: target.clone(),
            session,
        };
        self.attached.insert(target, tab.clone());
        Ok(tab)
    }

    /// Like `attach`, but tolerates targets that refuse lifecycle setup or have
    /// an open dialog blocking `Page.enable`.
    async fn attach_lenient(&mut self, target: String) -> Result<Tab, ScreenError> {
        if let Some(existing) = self.attached.get(&target) {
            return Ok(existing.clone());
        }
        let attached = self
            .devtools
            .call_within(
                Duration::from_secs(2),
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
                None,
            )
            .await?
            .ok_or_else(|| ScreenError("timed out attaching to browser target".to_owned()))?;
        let session = string(&attached, "sessionId")?;
        let _ = self
            .devtools
            .call_within(
                Duration::from_millis(500),
                "Page.enable",
                json!({}),
                Some(&session),
            )
            .await;
        let _ = self
            .devtools
            .call_within(
                Duration::from_millis(500),
                "Page.setLifecycleEventsEnabled",
                json!({"enabled": true}),
                Some(&session),
            )
            .await;
        let _ = self
            .devtools
            .call_within(
                Duration::from_millis(500),
                "Inspector.enable",
                json!({}),
                Some(&session),
            )
            .await;
        let tab = Tab {
            target: target.clone(),
            session,
        };
        self.attached.insert(target, tab.clone());
        Ok(tab)
    }

    /// Opens `url` in `tab`, and waits until it has loaded and painted.
    async fn navigate(&self, tab: &Tab, url: &str) -> Result<OpenedPage, ScreenError> {
        let session = Some(tab.session.as_str());
        self.clear_crashed(tab);
        // Its tab in front, and its window in front of the others.
        self.devtools
            .call("Page.bringToFront", json!({}), session)
            .await?;
        let deadline = Instant::now() + LOAD_TIME;
        let mut events = self.devtools.events();
        // Auto-accept any `beforeunload` dialog while navigating so dirty web
        // apps (editors, canvases, forms) don't stall `open_url` for 22s.
        // RAII guard ensures the task is aborted even if `navigate` is cancelled.
        struct AbortOnDrop(tokio::task::JoinHandle<()>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let mut dialog_events = self.devtools.events();
        let dismisser = AbortOnDrop(tokio::spawn({
            let devtools = self.devtools.clone();
            let dialogs = self.dialogs.clone();
            let sid = tab.session.clone();
            async move {
                loop {
                    match dialog_events.recv().await {
                        Ok(event) if event.method == CLOSED => break,
                        Ok(event)
                            if event.method == "Page.javascriptDialogOpening"
                                && event.session.as_deref() == Some(sid.as_str())
                                && event.params["type"] == "beforeunload" =>
                        {
                            let _ = devtools
                                .call(
                                    "Page.handleJavaScriptDialog",
                                    json!({"accept": true}),
                                    Some(&sid),
                                )
                                .await;
                            if let Ok(mut map) = dialogs.lock()
                                && map.get(&sid).is_some_and(|d| d.kind == "beforeunload")
                            {
                                map.remove(&sid);
                            }
                        }
                        Ok(_) | Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        }));
        // Answered once the server has answered: a slow one is still loading.
        let navigated = self
            .devtools
            .call_within(LOAD_TIME, "Page.navigate", json!({"url": url}), session)
            .await;
        drop(dismisser);
        let navigated = navigated?.unwrap_or_default();
        if let Some(error) = navigated["errorText"].as_str().filter(|e| !e.is_empty()) {
            return Err(ScreenError(format!(
                "the browser couldn't load it: {error}"
            )));
        }
        let outcome = match navigated["loaderId"].as_str() {
            None if navigated.is_null() => LoadOutcome::TimedOut,
            // A move within the page, which loads nothing.
            None => LoadOutcome::Loaded,
            Some(loader) => timeout_at(
                deadline,
                load(&mut events, &tab.session, &tab.target, loader),
            )
            .await
            .unwrap_or(Ok(LoadOutcome::TimedOut))?,
        };
        let (loaded, skip_paint) = match outcome {
            LoadOutcome::Loaded => (true, false),
            LoadOutcome::Stopped => (true, false),
            LoadOutcome::TimedOut => (false, false),
            LoadOutcome::DialogOpened(dialog) => {
                if let Ok(mut map) = self.dialogs.lock() {
                    map.insert(tab.session.clone(), dialog);
                }
                (false, true)
            }
            LoadOutcome::Crashed => {
                if let Ok(mut set) = self.crashed.lock() {
                    set.insert(tab.session.clone());
                    set.insert(tab.target.clone());
                }
                (false, true)
            }
        };
        if !skip_paint && self.tab_block(tab).is_none() {
            let paint = self.devtools.call(
                "Runtime.evaluate",
                json!({"expression": TWO_FRAMES, "awaitPromise": true}),
                session,
            );
            // A page that can't paint now (it isn't shown) still gets its turn.
            let _ = timeout(PAINT_TIME, paint).await;
        }
        let info = self
            .devtools
            .call(
                "Target.getTargetInfo",
                json!({"targetId": tab.target}),
                None,
            )
            .await?;
        Ok(OpenedPage {
            url: info["targetInfo"]["url"].as_str().unwrap_or(url).to_owned(),
            title: info["targetInfo"]["title"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            loaded,
        })
    }
}

enum LoadOutcome {
    Loaded,
    Stopped,
    TimedOut,
    DialogOpened(JsDialog),
    Crashed,
}

fn spawn_event_watcher(
    devtools: &Arc<DevTools>,
    dialogs: &Arc<std::sync::Mutex<HashMap<String, JsDialog>>>,
    crashed: &Arc<std::sync::Mutex<HashSet<String>>>,
) -> tokio::task::JoinHandle<()> {
    let mut events = devtools.events();
    let dialogs = dialogs.clone();
    let crashed = crashed.clone();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) if event.method == CLOSED => {
                    if let Ok(mut map) = dialogs.lock() {
                        map.clear();
                    }
                    if let Ok(mut set) = crashed.lock() {
                        set.clear();
                    }
                    break;
                }
                Ok(event) if event.method == "Page.javascriptDialogOpening" => {
                    if let Some(sid) = event.session {
                        let kind = event.params["type"].as_str().unwrap_or("alert").to_owned();
                        let message = event.params["message"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        if let Ok(mut map) = dialogs.lock() {
                            map.insert(sid, JsDialog { kind, message });
                        }
                    }
                }
                Ok(event) if event.method == "Page.javascriptDialogClosed" => {
                    if let Some(sid) = event.session
                        && let Ok(mut map) = dialogs.lock()
                    {
                        map.remove(&sid);
                    }
                }
                Ok(event) if event.method == "Inspector.targetCrashed" => {
                    if let Some(sid) = event.session {
                        if let Ok(mut map) = dialogs.lock() {
                            map.remove(&sid);
                        }
                        if let Ok(mut set) = crashed.lock() {
                            set.insert(sid);
                        }
                    }
                }
                Ok(event) if event.method == "Target.targetCrashed" => {
                    if let Some(tid) = event.params["targetId"].as_str()
                        && let Ok(mut set) = crashed.lock()
                    {
                        set.insert(tid.to_owned());
                    }
                }
                Ok(event)
                    if event.method == "Page.frameNavigated"
                        && event.params["frame"]["parentId"].is_null() =>
                {
                    if let Ok(mut set) = crashed.lock() {
                        if let Some(sid) = event.session.as_deref() {
                            set.remove(sid);
                        }
                        if let Some(fid) = event.params["frame"]["id"].as_str() {
                            set.remove(fid);
                        }
                    }
                }
                Ok(event) if event.method == "Target.detachedFromTarget" => {
                    if let Some(sid) = event.params["sessionId"].as_str() {
                        if let Ok(mut map) = dialogs.lock() {
                            map.remove(sid);
                        }
                        if let Ok(mut set) = crashed.lock() {
                            set.remove(sid);
                        }
                    }
                }
                Ok(event) if event.method == "Target.targetDestroyed" => {
                    if let Some(tid) = event.params["targetId"].as_str()
                        && let Ok(mut set) = crashed.lock()
                    {
                        set.remove(tid);
                    }
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    })
}

/// Waits for the `load` event of the navigation `loader` in `session`, or
/// of the one that replaced it: a page that sends the browser on (with
/// `location.replace`, say) before it has loaded never fires its own.
/// Returns promptly on non-`beforeunload` JS dialogs, download/204 stops
/// (`Page.frameStoppedLoading`), or renderer crashes.
async fn load(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    session: &str,
    target: &str,
    loader: &str,
) -> Result<LoadOutcome, ScreenError> {
    let mut loader = loader.to_owned();
    let mut started_or_navigated = false;
    loop {
        match events.recv().await {
            Ok(event) if event.method == CLOSED => {
                return Err(ScreenError("the browser exited".to_owned()));
            }
            Ok(event)
                if (event.method == "Inspector.targetCrashed"
                    && event.session.as_deref() == Some(session))
                    || (event.method == "Target.targetCrashed"
                        && event.params["targetId"].as_str() == Some(target))
                    || (event.method == "Target.detachedFromTarget"
                        && event.params["sessionId"].as_str() == Some(session)) =>
            {
                return Ok(LoadOutcome::Crashed);
            }
            Ok(event)
                if event.method == "Page.javascriptDialogOpening"
                    && event.session.as_deref() == Some(session)
                    && event.params["type"] != "beforeunload" =>
            {
                let kind = event.params["type"].as_str().unwrap_or("alert").to_owned();
                let message = event.params["message"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                return Ok(LoadOutcome::DialogOpened(JsDialog { kind, message }));
            }
            Ok(event)
                if event.method == "Page.frameStartedLoading"
                    && event.session.as_deref() == Some(session)
                    && event.params["frameId"].as_str() == Some(target) =>
            {
                started_or_navigated = true;
            }
            Ok(event)
                if event.method == "Page.frameNavigated"
                    && event.session.as_deref() == Some(session)
                    && event.params["frame"]["parentId"].is_null() =>
            {
                started_or_navigated = true;
                if let Some(next) = event.params["frame"]["loaderId"].as_str() {
                    next.clone_into(&mut loader);
                }
            }
            Ok(event)
                if event.method == "Page.lifecycleEvent"
                    && event.session.as_deref() == Some(session)
                    && event.params["loaderId"] == loader =>
            {
                started_or_navigated = true;
                if event.params["name"] == "load" {
                    return Ok(LoadOutcome::Loaded);
                }
            }
            Ok(event)
                if started_or_navigated
                    && event.method == "Page.frameStoppedLoading"
                    && event.session.as_deref() == Some(session)
                    && event.params["frameId"].as_str() == Some(target) =>
            {
                return Ok(LoadOutcome::Stopped);
            }
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return Ok(LoadOutcome::TimedOut),
        }
    }
}

/// A string field of a DevTools result.
fn string(result: &Value, name: &str) -> Result<String, ScreenError> {
    result[name]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ScreenError(format!("the browser's answer has no {name}: {result}")))
}
