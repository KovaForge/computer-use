//! Waiting for a page the agent's input sent the browser to. The screen
//! keeps still while a slow server answers, so the usual settle would let a
//! click on a link return with the old page on the screen; this follows the
//! navigation over DevTools instead, as `open_url` does.
//!
//! Only while the browser is the app in front, and only in the agent's own
//! tabs (the ones `open_url` opens pages in). Their events are listened to
//! from before the input. Once the screen has settled after it, a round trip
//! to each tab's page lets any navigation the page's handler of the input
//! started be reported; then each tab's navigation to a new document in its
//! main frame (`Page.frameStartedNavigating` of another document, or
//! `Page.frameRequestedNavigation` in the same tab, for a browser that
//! doesn't report the first) is followed on its own, a new one in the same
//! tab replacing the last. The wait goes on until each has come to its
//! `load` (matched by its loader id, or the one of the document that
//! replaced it), its main frame has stopped loading without one (a 204, a
//! download) or its tab has gone (closed, crashed or detached); or until
//! `LOAD_TIME` from the input, or the call is stopped, whichever is first;
//! then two frames to paint and the usual settle. A move within the page
//! loads no document and is not waited for; neither is input that starts
//! nothing.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use domain::limits::is_browser;
use ports::{InputGate, ScreenError};
use serde_json::{Value, json};
use tokio::sync::broadcast::{self, error::RecvError, error::TryRecvError};
use tokio::time::{Instant, timeout};

use crate::browser::{LOAD_TIME, PAINT_TIME, TWO_FRAMES, Tab};
use crate::devtools::{CLOSED, DevTools, Event};
use crate::process::ScreenChild;

/// How long a page may take to answer the round trip after the input: a
/// page that is busy (or shows a dialog) just isn't asked any longer.
const ASK_TIME: Duration = Duration::from_millis(250);
/// How often a wait looks whether its call was stopped.
const POLL: Duration = Duration::from_millis(50);

/// The agent's tabs, listened to from before an input.
pub(crate) struct Watch {
    devtools: Arc<DevTools>,
    tabs: Vec<Watched>,
    events: broadcast::Receiver<Event>,
    /// When the wait for a load started by the input ends.
    deadline: Instant,
    /// The tab whose navigation started last, which is painted.
    latest: Option<usize>,
}

/// One of the agent's tabs.
struct Watched {
    tab: Tab,
    /// Its navigation being followed, once one started.
    following: Option<Following>,
    /// It was closed, crashed or detached.
    gone: bool,
    /// A JS modal dialog is currently open on this tab, blocking `Runtime.evaluate`.
    dialog_open: bool,
}

/// A navigation to a new document in a tab's main frame.
struct Following {
    /// The loader of the document it loads, once known.
    loader: Option<String>,
    /// It loaded, or ended without a document.
    done: bool,
}

impl ScreenChild {
    /// A watch on the agent's tabs, if the browser is the app in front.
    /// Nothing waits for it: while `open_url` holds the browser, input
    /// isn't watched.
    pub(crate) async fn watch_navigation(&self) -> Option<Watch> {
        let (devtools, tabs) = self.browser.try_lock().ok()?.as_ref()?.tabs()?;
        let front = self.status().await.ok()?.front?;
        if !self.apps.of(front).is_some_and(|app| is_browser(&app)) {
            return None;
        }
        Some(Watch {
            events: devtools.events(),
            devtools,
            tabs: tabs
                .into_iter()
                .map(|tab| Watched {
                    tab,
                    following: None,
                    gone: false,
                    dialog_open: false,
                })
                .collect(),
            deadline: Instant::now() + LOAD_TIME,
            latest: None,
        })
    }

    /// After the input `watch` was made for has settled: if it started
    /// navigations, waits for their loads, or until `gate`'s call is
    /// stopped, then for the new page to be on the screen. A load that
    /// doesn't come in time is no error: the screen shows what there is.
    pub(crate) async fn follow_navigation(
        &self,
        mut watch: Watch,
        gate: &dyn InputGate,
    ) -> Result<(), ScreenError> {
        watch.catch_up();
        let sessions: Vec<String> = watch
            .tabs
            .iter()
            .filter(|w| !w.gone && !w.dialog_open)
            .map(|w| w.tab.session.clone())
            .collect();
        for session in &sessions {
            if gate.stopped() {
                return Ok(());
            }
            let ask = watch.devtools.call_within(
                ASK_TIME,
                "Runtime.evaluate",
                json!({"expression": "0"}),
                Some(session),
            );
            let _ = unless_stopped(gate, ask).await;
        }
        watch.catch_up();
        if watch.latest.is_none() {
            return Ok(());
        }
        self.clear_a11y_cache();
        watch.wait(gate).await;
        self.clear_a11y_cache();
        if gate.stopped() {
            return Ok(());
        }
        let before_paint = self.status().await?.commits;
        if let Some(watched) = watch
            .latest
            .and_then(|tab| watch.tabs.get(tab))
            .filter(|w| !w.gone && !w.dialog_open)
        {
            let paint = watch.devtools.call(
                "Runtime.evaluate",
                json!({"expression": TWO_FRAMES, "awaitPromise": true}),
                Some(&watched.tab.session),
            );
            // A page that can't paint now still gets its turn.
            let _ = unless_stopped(gate, timeout(PAINT_TIME, paint)).await;
        }
        self.settled_since(before_paint, gate).await
    }
}

/// Runs `future` until it ends or `gate`'s call is stopped: `None` if
/// stopped first.
async fn unless_stopped<F: Future>(gate: &dyn InputGate, future: F) -> Option<F::Output> {
    let mut future = pin!(future);
    loop {
        if gate.stopped() {
            return None;
        }
        if let Ok(out) = timeout(POLL, &mut future).await {
            return Some(out);
        }
    }
}

impl Watch {
    /// Follows the events so far.
    fn catch_up(&mut self) {
        loop {
            match self.events.try_recv() {
                Ok(event) => self.follow(&event),
                Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty | TryRecvError::Closed) => return,
            }
        }
    }

    /// Whether a navigation followed hasn't ended yet.
    fn loading(&self) -> bool {
        self.tabs
            .iter()
            .any(|w| w.following.as_ref().is_some_and(|f| !f.done))
    }

    /// Follows the events until every navigation followed is done, the
    /// deadline, or `gate`'s call is stopped.
    async fn wait(&mut self, gate: &dyn InputGate) {
        while self.loading() && !gate.stopped() {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match timeout(left.min(POLL), self.events.recv()).await {
                Ok(Ok(event)) => self.follow(&event),
                Ok(Err(RecvError::Lagged(_))) | Err(_) => {}
                Ok(Err(RecvError::Closed)) => return,
            }
        }
    }

    /// Takes in what `event` says about the tabs and their main frames.
    fn follow(&mut self, event: &Event) {
        let params = &event.params;
        if event.method == CLOSED {
            for watched in &mut self.tabs {
                watched.gone = true;
                if let Some(following) = &mut watched.following {
                    following.done = true;
                }
            }
            return;
        }
        let Some(tab) = self
            .tabs
            .iter()
            .position(|w| match event.session.as_deref() {
                // The browser's own events about the tab.
                None => match event.method.as_str() {
                    "Target.detachedFromTarget" => params["sessionId"] == w.tab.session,
                    "Target.targetDestroyed" | "Target.targetCrashed" => {
                        params["targetId"] == w.tab.target
                    }
                    "Browser.downloadWillBegin" => params["frameId"] == w.tab.target,
                    _ => false,
                },
                Some(session) => session == w.tab.session,
            })
        else {
            return;
        };
        let latest = &mut self.latest;
        let Some(watched) = self.tabs.get_mut(tab).filter(|w| !w.gone) else {
            return;
        };
        let main = watched.tab.target.as_str();
        let in_main = |frame: &Value| frame.as_str() == Some(main);
        let mut start = |loader: Option<String>| {
            *latest = Some(tab);
            Some(Following {
                loader,
                done: false,
            })
        };
        match event.method.as_str() {
            "Page.frameStartedNavigating"
                if in_main(&params["frameId"])
                    && !matches!(
                        params["navigationType"].as_str(),
                        Some("sameDocument" | "historySameDocument")
                    ) =>
            {
                watched.following = start(params["loaderId"].as_str().map(str::to_owned));
            }
            "Page.frameRequestedNavigation"
                if in_main(&params["frameId"]) && params["disposition"] == "currentTab" =>
            {
                watched.following = start(None);
            }
            // The document that came of it, or of one that replaced it.
            "Page.frameNavigated" if in_main(&params["frame"]["id"]) => {
                if let (Some(following), Some(loader)) =
                    (&mut watched.following, params["frame"]["loaderId"].as_str())
                {
                    following.loader = Some(loader.to_owned());
                }
            }
            "Page.lifecycleEvent" if in_main(&params["frameId"]) && params["name"] == "load" => {
                if let Some(following) = &mut watched.following
                    && following
                        .loader
                        .as_deref()
                        .is_some_and(|loader| params["loaderId"] == loader)
                {
                    following.done = true;
                }
            }
            // Done loading, with a new document or none.
            "Page.frameStoppedLoading" if in_main(&params["frameId"]) => {
                if let Some(following) = &mut watched.following {
                    following.done = true;
                }
            }
            "Browser.downloadWillBegin" => {
                if let Some(following) = &mut watched.following {
                    following.done = true;
                }
            }
            // A JS modal dialog blocks load events and `Runtime.evaluate`: return immediately so the agent sees it.
            "Page.javascriptDialogOpening" => {
                watched.dialog_open = true;
                if let Some(following) = &mut watched.following {
                    following.done = true;
                }
            }
            "Page.javascriptDialogClosed" => {
                watched.dialog_open = false;
            }
            // The tab went away: nothing more will load in it.
            "Target.detachedFromTarget"
            | "Target.targetDestroyed"
            | "Target.targetCrashed"
            | "Inspector.targetCrashed"
            | "Inspector.detached" => {
                watched.gone = true;
                if let Some(following) = &mut watched.following {
                    following.done = true;
                }
            }
            _ => {}
        }
    }
}
