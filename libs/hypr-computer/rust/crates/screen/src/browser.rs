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
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use command_fds::{CommandFdExt, FdMapping};
use domain::profiles::ProfileName;
use ports::{
    BrowserTab, DownloadInfo, DownloadState, InputGate, Launched, OpenedPage, ScreenError,
    TabSelector, WebPage,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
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
    /// Stable discovery order of live page targets, for deterministic 1-based tab ids.
    tab_order: Vec<String>,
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
    /// Persistent per-session directory where browser downloads land.
    downloads_dir: PathBuf,
}

/// One browser download tracked by `Browser.downloadWillBegin` / `downloadProgress`.
#[derive(Clone, Debug)]
pub(crate) struct TrackedDownload {
    pub(crate) guid: String,
    pub(crate) info: DownloadInfo,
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
    title: String,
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
        let (tab, on_start_page, created_new) = match self
            .tab_in(&mut running, page.private, page.new_tab, profile)
            .await
        {
            // It exited as this call began, as when the agent has just
            // closed its last window: start it again.
            Err(_) if running.as_ref().is_some_and(|b| b.devtools.closed()) => {
                self.tab_in(&mut running, page.private, page.new_tab, profile)
                    .await?
            }
            other => other?,
        };
        let Some(browser) = running.as_mut() else {
            return Err(ScreenError("the browser has exited".to_owned()));
        };
        if gate.stopped() {
            if created_new {
                let _ = browser
                    .devtools
                    .call_within(
                        Duration::from_millis(500),
                        "Target.closeTarget",
                        json!({"targetId": tab.target}),
                        None,
                    )
                    .await;
                browser.forget_target(&tab.target);
            }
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

    /// Lists open tabs in the running browser in stable 1-based order.
    /// Returns an empty list if no browser is running.
    pub(crate) async fn list_browser_tabs(&self) -> Result<Vec<BrowserTab>, ScreenError> {
        let mut running = self.browser.lock().await;
        if running.as_ref().is_some_and(|b| b.devtools.closed()) {
            *running = None;
        }
        let Some(browser) = running.as_mut() else {
            return Ok(Vec::new());
        };
        let _ = browser.sync_active_tab().await;
        let entries = browser.ordered_tab_entries().await?;
        Ok(entries.into_iter().map(|(_, tab)| tab).collect())
    }

    /// Activates (or closes, when `close` is true) the browser tab matching
    /// `selector`, updating active tab tracking and settling the screen.
    pub(crate) async fn switch_browser_tab(
        &self,
        selector: TabSelector,
        close: bool,
        gate: &dyn InputGate,
    ) -> Result<BrowserTab, ScreenError> {
        let mut running = self.browser.lock().await;
        if running.as_ref().is_some_and(|b| b.devtools.closed()) {
            *running = None;
        }
        let Some(browser) = running.as_mut() else {
            return Err(ScreenError(
                "no browser is running; call open_url first".to_owned(),
            ));
        };
        let _ = browser.sync_active_tab().await;
        let entries = browser.ordered_tab_entries().await?;
        if entries.is_empty() {
            return Err(ScreenError("no browser tabs are open".to_owned()));
        }
        let (target_id, chosen) = select_tab(entries, &selector)?;
        if gate.stopped() {
            return Err(ScreenError("the call was stopped".to_owned()));
        }
        let before_commits = self.status().await?.commits;
        self.clear_a11y_cache();
        if close {
            let reply = browser
                .devtools
                .call("Target.closeTarget", json!({"targetId": target_id}), None)
                .await?;
            if reply["success"] == json!(false) {
                return Err(ScreenError(
                    "the browser couldn't close that tab".to_owned(),
                ));
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut closed = false;
            let mut blocked_by_dialog = false;
            while !gate.stopped() && Instant::now() < deadline {
                if browser.devtools.closed() {
                    closed = true;
                    break;
                }
                let gone = browser
                    .pages()
                    .await
                    .map(|pages| !pages.iter().any(|p| p.target == target_id))
                    .unwrap_or(true);
                if gone {
                    closed = true;
                    break;
                }
                if browser
                    .attached
                    .get(&target_id)
                    .is_some_and(|t| browser.open_dialog(&t.session).is_some())
                {
                    blocked_by_dialog = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            if !closed && blocked_by_dialog {
                return Err(ScreenError(
                    "a JavaScript dialog kept the tab open; dismiss it with key Return or Escape"
                        .to_owned(),
                ));
            }
            browser.forget_target(&target_id);
            if browser.devtools.closed() {
                *running = None;
            } else {
                let _ = browser.sync_active_tab().await;
            }
            self.clear_a11y_cache();
            if !gate.stopped() {
                self.settled_since(before_commits, gate).await?;
            }
            return Ok(chosen);
        }

        let tab = browser.attach_lenient(target_id.clone()).await?;
        browser
            .devtools
            .call(
                "Target.activateTarget",
                json!({"targetId": target_id}),
                None,
            )
            .await?;
        if browser.tab_block(&tab).is_none() {
            let _ = browser
                .devtools
                .call_within(
                    Duration::from_millis(500),
                    "Page.bringToFront",
                    json!({}),
                    Some(&tab.session),
                )
                .await;
            let _ = browser
                .devtools
                .call_within(
                    Duration::from_millis(500),
                    "Runtime.evaluate",
                    json!({"expression": TWO_FRAMES, "awaitPromise": true}),
                    Some(&tab.session),
                )
                .await;
        }
        browser.active = Some(tab.clone());
        if chosen.private {
            browser.private_tab = Some(tab);
        } else {
            browser.tab = Some(tab);
        }
        self.clear_a11y_cache();
        if !gate.stopped() {
            self.settled_since(before_commits, gate).await?;
        }
        Ok(BrowserTab {
            active: true,
            ..chosen
        })
    }

    /// The tab `private` or normal pages open in, in the running browser,
    /// which is started first on `profile` (with its lock) if it isn't
    /// running; whether it shows the start page; and whether it was newly
    /// created for this call.
    async fn tab_in(
        &self,
        running: &mut Option<Browser>,
        private: bool,
        new_tab: bool,
        profile: Option<Saved<'_>>,
    ) -> Result<(Tab, bool, bool), ScreenError> {
        if running.as_ref().is_some_and(|b| b.devtools.closed()) {
            *running = None;
        }
        let browser = match running {
            Some(browser) => browser,
            None => running.insert(self.start_browser(profile).await?),
        };
        browser.tab(private, new_tab).await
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
                let watcher = spawn_event_watcher(
                    &devtools,
                    &dialogs,
                    &crashed,
                    &self.downloads,
                    &self.download_notify,
                    self.downloads_dir.clone(),
                );
                let browser = Browser {
                    devtools,
                    tab: None,
                    private_tab: None,
                    active: None,
                    attached: HashMap::new(),
                    tab_order: Vec::new(),
                    dialogs,
                    crashed,
                    watcher,
                    private: None,
                    no_window_yet: matches!(launched, Launched::NoWindow { .. }).then_some(before),
                    saved: saved.is_some(),
                    downloads_dir: self.downloads_dir.clone(),
                };
                browser.configure_downloads(None).await;
                Ok(browser)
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

    /// Lists browser downloads tracked in this session, optionally waiting up
    /// to `wait` for in-flight downloads to finish (stopping promptly if `gate`
    /// reports a user stop).
    pub(crate) async fn list_downloads(
        &self,
        wait: Duration,
        gate: &dyn InputGate,
    ) -> Result<Vec<DownloadInfo>, ScreenError> {
        tokio::task::yield_now().await;
        let snapshot = || -> Vec<DownloadInfo> {
            self.downloads
                .lock()
                .map(|list| list.iter().map(|d| d.info.clone()).collect())
                .unwrap_or_default()
        };
        if wait.is_zero() {
            return Ok(snapshot());
        }
        let deadline = Instant::now() + wait;
        loop {
            let notified = self.download_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let list = snapshot();
            let in_flight = list.iter().any(|d| d.state == DownloadState::InProgress);
            if !list.is_empty() && !in_flight {
                return Ok(list);
            }
            if list.is_empty() {
                let browser_alive = self
                    .browser
                    .try_lock()
                    .map(|b| b.as_ref().is_some_and(|br| !br.devtools.closed()))
                    .unwrap_or(true);
                if !browser_alive {
                    return Ok(list);
                }
            }
            if gate.stopped() {
                return Err(ScreenError("the call was stopped".to_owned()));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(list);
            }
            let slice = remaining.min(Duration::from_millis(25));
            tokio::select! {
                () = notified => {}
                () = tokio::time::sleep(slice) => {}
            }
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

    /// The active browser tab's URL, read cheaply without touching the DOM.
    pub(crate) async fn active_browser_url(&self) -> Option<String> {
        let mut guard = self.browser.lock().await;
        let browser = guard.as_mut()?;
        browser.active_tab_url().await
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
    /// Configures Chromium to direct downloads in `context` (or the default
    /// browser context when `None`) into `self.downloads_dir` and emit
    /// `Browser.downloadWillBegin` / `Browser.downloadProgress` events.
    async fn configure_downloads(&self, context: Option<&str>) {
        if ensure_private_downloads_dir(&self.downloads_dir).is_err() {
            return;
        }
        let mut params = json!({
            "behavior": "allowAndName",
            "downloadPath": self.downloads_dir.to_string_lossy(),
            "eventsEnabled": true,
        });
        if let Some(ctx) = context {
            params["browserContextId"] = json!(ctx);
        }
        let _ = self
            .devtools
            .call_within(
                Duration::from_secs(5),
                "Browser.setDownloadBehavior",
                params,
                None,
            )
            .await;
    }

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

    /// The URL of the active browser tab, read cheaply from `Target.getTargets`.
    pub(crate) async fn active_tab_url(&mut self) -> Option<String> {
        if self.devtools.closed() {
            return None;
        }
        let pages = self.pages().await.ok()?;
        if pages.is_empty() {
            return None;
        }
        if let [only] = pages.as_slice() {
            return Some(only.url.clone());
        }
        let active_target = if let Some((_, tab, _)) = self.sync_active_tab().await {
            Some(tab.target)
        } else {
            self.active.as_ref().map(|t| t.target.clone())
        };
        if let Some(target) = active_target {
            if let Some(page) = pages.iter().find(|p| p.target == target) {
                return Some(page.url.clone());
            }
            if let Ok(fresh) = self.pages().await
                && let Some(page) = fresh.iter().find(|p| p.target == target)
            {
                return Some(page.url.clone());
            }
        }
        pages.first().map(|p| p.url.clone())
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
        self.sync_tab_order(&pages);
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

    /// Keeps `tab_order` in sync with `pages`, pruning closed targets and
    /// appending newly seen ones at the end.
    fn sync_tab_order(&mut self, pages: &[Page]) {
        let live: HashSet<&str> = pages.iter().map(|p| p.target.as_str()).collect();
        self.tab_order.retain(|id| live.contains(id.as_str()));
        for page in pages {
            if !self.tab_order.iter().any(|id| id == &page.target) {
                self.tab_order.push(page.target.clone());
            }
        }
    }

    /// Whether `context` is this browser's private (incognito) browser context.
    fn is_private_context(&self, context: &str) -> bool {
        self.private
            .as_deref()
            .is_some_and(|ctx| !ctx.is_empty() && ctx == context)
    }

    /// Removes `target_id` from all local tracking state after closing it.
    fn forget_target(&mut self, target_id: &str) {
        self.tab_order.retain(|id| id != target_id);
        if let Some(removed) = self.attached.remove(target_id) {
            if let Ok(mut dialogs) = self.dialogs.lock() {
                dialogs.remove(&removed.session);
            }
            if let Ok(mut crashed) = self.crashed.lock() {
                crashed.remove(&removed.session);
                crashed.remove(&removed.target);
            }
        }
        if self.active.as_ref().is_some_and(|t| t.target == target_id) {
            self.active = None;
        }
        if self.tab.as_ref().is_some_and(|t| t.target == target_id) {
            self.tab = None;
        }
        if self
            .private_tab
            .as_ref()
            .is_some_and(|t| t.target == target_id)
        {
            self.private_tab = None;
        }
    }

    /// Open user-visible tabs in stable 1-based order, paired with their CDP
    /// `targetId`. Filters out the internal `START_PAGE` placeholder.
    async fn ordered_tab_entries(&mut self) -> Result<Vec<(String, BrowserTab)>, ScreenError> {
        let pages = self.pages().await?;
        self.sync_tab_order(&pages);
        let mut by_id: HashMap<String, Page> =
            pages.into_iter().map(|p| (p.target.clone(), p)).collect();
        let active_target = self.active.as_ref().map(|t| t.target.clone());
        let mut ordered = Vec::with_capacity(self.tab_order.len());
        for id in &self.tab_order {
            if let Some(page) = by_id.remove(id)
                && page.url != START_PAGE
            {
                ordered.push(page);
            }
        }
        let entries = ordered
            .into_iter()
            .enumerate()
            .map(|(idx, p)| {
                let target = p.target;
                let tab = BrowserTab {
                    id: idx + 1,
                    title: p.title,
                    url: BrowserTab::redact_url(&p.url),
                    active: active_target.as_deref() == Some(target.as_str()),
                    private: self.is_private_context(&p.context),
                };
                (target, tab)
            })
            .collect();
        Ok(entries)
    }

    /// The tab `private` or normal pages open in: when `new_tab` is false, the
    /// last one if it is still there, or else another of the browser's normal
    /// pages, or else a new window; when `new_tab` is true, a new tab in the
    /// matching context (reusing an untouched start page or opening a new
    /// window if no window exists in that context yet). Returns the tab,
    /// whether it shows the start page, and whether it was newly created.
    async fn tab(
        &mut self,
        private: bool,
        new_tab: bool,
    ) -> Result<(Tab, bool, bool), ScreenError> {
        let context = match (private, &self.private) {
            (false, _) => None,
            (true, Some(context)) => Some(context.clone()),
            (true, None) => {
                let created = self
                    .devtools
                    .call("Target.createBrowserContext", json!({}), None)
                    .await?;
                let context = string(&created, "browserContextId")?;
                self.configure_downloads(Some(&context)).await;
                self.private = Some(context.clone());
                Some(context)
            }
        };
        let all_pages = self.pages().await?;
        self.sync_tab_order(&all_pages);
        let pages: Vec<Page> = all_pages
            .into_iter()
            .filter(|p| match &context {
                Some(private) => p.context == *private,
                None => self.private.as_ref() != Some(&p.context),
            })
            .collect();

        if new_tab {
            let (target, created_new) = match pages.as_slice() {
                [only] if only.url == START_PAGE => (only.target.clone(), false),
                _ => {
                    let mut params = json!({"url": START_PAGE});
                    if pages.is_empty() {
                        params["newWindow"] = json!(true);
                    }
                    if let Some(context) = &context {
                        params["browserContextId"] = json!(context);
                    }
                    let created = self
                        .devtools
                        .call("Target.createTarget", params, None)
                        .await?;
                    let target = string(&created, "targetId")?;
                    if !self.tab_order.iter().any(|id| id == &target) {
                        self.tab_order.push(target.clone());
                    }
                    (target, true)
                }
            };
            let tab = self.attach(target).await?;
            *(if private {
                &mut self.private_tab
            } else {
                &mut self.tab
            }) = Some(tab.clone());
            return Ok((tab, true, created_new));
        }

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
            return Ok((tab.clone(), page.url == START_PAGE, false));
        }
        let (target, created_new) = match (pages.first(), &context) {
            (Some(page), None) => (page.target.clone(), false),
            _ => {
                let mut params = json!({"url": START_PAGE, "newWindow": true});
                if let Some(context) = &context {
                    params["browserContextId"] = json!(context);
                }
                let created = self
                    .devtools
                    .call("Target.createTarget", params, None)
                    .await?;
                let target = string(&created, "targetId")?;
                if !self.tab_order.iter().any(|id| id == &target) {
                    self.tab_order.push(target.clone());
                }
                (target, true)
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
        Ok((tab, on_start_page, created_new))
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
            .filter(|t| {
                let url = t["url"].as_str().unwrap_or_default();
                !url.starts_with("devtools://") && !url.starts_with("chrome-extension://")
            })
            .map(|t| Page {
                target: field(t, "targetId"),
                context: field(t, "browserContextId"),
                url: field(t, "url"),
                title: field(t, "title"),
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
    downloads: &Arc<std::sync::Mutex<Vec<TrackedDownload>>>,
    download_notify: &Arc<Notify>,
    downloads_dir: PathBuf,
) -> tokio::task::JoinHandle<()> {
    let mut events = devtools.events();
    let dialogs = dialogs.clone();
    let crashed = crashed.clone();
    let downloads = downloads.clone();
    let download_notify = download_notify.clone();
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
                    download_notify.notify_waiters();
                    break;
                }
                Ok(event) if event.method == "Browser.downloadWillBegin" => {
                    if let Some(guid) = event.params["guid"].as_str().filter(|g| !g.is_empty()) {
                        let suggested = event.params["suggestedFilename"]
                            .as_str()
                            .unwrap_or_default();
                        let filename = sanitize_download_filename(suggested, guid);
                        let url = event.params["url"].as_str().and_then(redact_download_url);
                        if let Ok(mut list) = downloads.lock() {
                            if let Some(existing) = list.iter_mut().find(|d| d.guid == guid) {
                                existing.info.filename = filename;
                                existing.info.url = url;
                            } else {
                                list.push(TrackedDownload {
                                    guid: guid.to_owned(),
                                    info: DownloadInfo {
                                        filename,
                                        state: DownloadState::InProgress,
                                        received_bytes: 0,
                                        total_bytes: None,
                                        path: None,
                                        url,
                                    },
                                });
                            }
                        }
                        download_notify.notify_waiters();
                    }
                }
                Ok(event) if event.method == "Browser.downloadProgress" => {
                    if let Some(guid) = event.params["guid"].as_str().filter(|g| !g.is_empty()) {
                        let received = cdp_u64(&event.params["receivedBytes"]).unwrap_or(0);
                        let total = cdp_u64(&event.params["totalBytes"]).filter(|&n| n > 0);
                        let state = match event.params["state"].as_str() {
                            Some("completed") => DownloadState::Completed,
                            Some("canceled") => DownloadState::Canceled,
                            _ => DownloadState::InProgress,
                        };
                        let cdp_file_path = event.params["filePath"].as_str().map(str::to_owned);
                        let (filename, already_has_path) = downloads
                            .lock()
                            .ok()
                            .and_then(|list| {
                                list.iter()
                                    .find(|d| d.guid == guid)
                                    .map(|d| (d.info.filename.clone(), d.info.path.is_some()))
                            })
                            .unwrap_or_else(|| (sanitize_download_filename("", guid), false));
                        let finalized = if state == DownloadState::Completed && !already_has_path {
                            finalize_download_file(
                                &downloads_dir,
                                guid,
                                &filename,
                                cdp_file_path.as_deref(),
                            )
                        } else {
                            None
                        };
                        if let Ok(mut list) = downloads.lock() {
                            let entry = match list.iter_mut().find(|d| d.guid == guid) {
                                Some(existing) => existing,
                                None => {
                                    list.push(TrackedDownload {
                                        guid: guid.to_owned(),
                                        info: DownloadInfo {
                                            filename,
                                            state,
                                            received_bytes: received,
                                            total_bytes: total,
                                            path: None,
                                            url: None,
                                        },
                                    });
                                    match list.last_mut() {
                                        Some(last) => last,
                                        None => continue,
                                    }
                                }
                            };
                            entry.info.state = state;
                            entry.info.received_bytes = received;
                            if total.is_some() {
                                entry.info.total_bytes = total;
                            }
                            if let Some((final_path, file_size)) = finalized {
                                entry.info.path = Some(final_path);
                                if entry.info.received_bytes == 0 && file_size > 0 {
                                    entry.info.received_bytes = file_size;
                                }
                            }
                        }
                        download_notify.notify_waiters();
                    }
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

/// Picks the single tab entry matching `selector`, or returns an actionable
/// error if none or multiple match.
fn select_tab(
    entries: Vec<(String, BrowserTab)>,
    selector: &TabSelector,
) -> Result<(String, BrowserTab), ScreenError> {
    match selector {
        TabSelector::Id(id) => {
            let count = entries.len();
            entries
                .into_iter()
                .find(|(_, tab)| tab.id == *id)
                .ok_or_else(|| {
                    ScreenError(format!(
                        "no tab with id {id} (open tabs: 1..={count}); call `tabs` to see open tabs"
                    ))
                })
        }
        TabSelector::Match(query) => {
            let needle = query.trim().to_ascii_lowercase();
            let exact: Vec<usize> = entries
                .iter()
                .enumerate()
                .filter(|(_, (_, tab))| {
                    tab.title.to_ascii_lowercase() == needle
                        || tab.url.to_ascii_lowercase() == needle
                })
                .map(|(i, _)| i)
                .collect();
            let picked = if exact.len() == 1 {
                exact
            } else {
                entries
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, tab))| {
                        tab.title.to_ascii_lowercase().contains(&needle)
                            || tab.url.to_ascii_lowercase().contains(&needle)
                    })
                    .map(|(i, _)| i)
                    .collect()
            };
            match picked.as_slice() {
                [] => Err(ScreenError(format!(
                    "no tab matches {query:?}; call `tabs` to see open tabs"
                ))),
                [only] => entries
                    .into_iter()
                    .nth(*only)
                    .ok_or_else(|| ScreenError("matched tab disappeared".to_owned())),
                many => {
                    let summary: Vec<String> = many
                        .iter()
                        .filter_map(|&i| entries.get(i))
                        .map(|(_, t)| format!("[{}] {:?}", t.id, t.title))
                        .collect();
                    Err(ScreenError(format!(
                        "multiple tabs match {query:?}: {}. Pass `id` or a more specific `match`.",
                        summary.join(", ")
                    )))
                }
            }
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

fn cdp_u64(val: &Value) -> Option<u64> {
    val.as_u64().or_else(|| {
        val.as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f as u64)
    })
}

fn ensure_private_downloads_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    if let Some(parent) = dir.parent()
        && let Ok(meta) = fs::symlink_metadata(parent)
        && meta.is_dir()
        && meta.permissions().mode() & 0o7777 != 0o700
    {
        let _ = fs::set_permissions(parent, Permissions::from_mode(0o700));
    }
    if fs::symlink_metadata(dir)?.permissions().mode() & 0o7777 != 0o700 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Sanitizes a server-suggested download filename into a safe single path
/// component that cannot traverse directories or inject control characters.
fn sanitize_download_filename(suggested: &str, guid: &str) -> String {
    let leaf = suggested.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = leaf
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    let capped: String = trimmed.chars().take(180).collect();
    if capped.is_empty() || capped == "." || capped == ".." {
        let short: String = guid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(12)
            .collect();
        if short.is_empty() {
            "download".to_owned()
        } else {
            format!("download-{short}")
        }
    } else {
        capped
    }
}

/// Strips embedded `userinfo@`, query strings, and fragments from a download URL
/// so tokens or credentials never leak into `downloads` output.
fn redact_download_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
        return Some("data:".to_owned());
    }
    if let Some(rest) = trimmed
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("blob:"))
        .and_then(|_| trimmed.get(5..))
    {
        return redact_download_url(rest).map(|inner| format!("blob:{inner}"));
    }
    let (scheme, rest) = trimmed.split_once("://")?;
    let before_qf = rest.split(['?', '#']).next().unwrap_or(rest);
    let auth_end = before_qf.find(['/', '\\']).unwrap_or(before_qf.len());
    let (authority, path) = before_qf.split_at(auth_end);
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return None;
    }
    Some(format!(
        "{}://{host_port}{path}",
        scheme.to_ascii_lowercase()
    ))
}

fn unique_download_path(dir: &Path, filename: &str) -> PathBuf {
    let direct = dir.join(filename);
    if fs::symlink_metadata(&direct).is_err() {
        return direct;
    }
    let (stem, ext) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (filename, None),
    };
    for n in 2..10_000u32 {
        let candidate_name = match ext {
            Some(ext) => format!("{stem}-{n}.{ext}"),
            None => format!("{stem}-{n}"),
        };
        let candidate = dir.join(candidate_name);
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    direct
}

/// Locates the completed download file written by Chromium (`allowAndName`
/// writes `<downloadPath>/<guid>`) and renames it to a clean unique filename
/// inside `downloads_dir` so agents can directly read it.
fn finalize_download_file(
    downloads_dir: &Path,
    guid: &str,
    filename: &str,
    cdp_file_path: Option<&str>,
) -> Option<(String, u64)> {
    let mut candidates = Vec::with_capacity(3);
    if let Some(path) = cdp_file_path {
        let p = PathBuf::from(path);
        if p.starts_with(downloads_dir) {
            candidates.push(p);
        }
    }
    candidates.push(downloads_dir.join(guid));
    candidates.push(downloads_dir.join(filename));

    let src = candidates
        .into_iter()
        .find(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))?;

    let final_path = if src.file_name().and_then(|n| n.to_str()) == Some(filename) {
        src
    } else {
        let dest = unique_download_path(downloads_dir, filename);
        if fs::rename(&src, &dest).is_ok() {
            dest
        } else {
            src
        }
    };
    let size = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    Some((final_path.to_string_lossy().into_owned(), size))
}
