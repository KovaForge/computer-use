//! The screen a tool call gets once the guard lets it through. It asks the
//! owner before every input, so a stop reaches an input in progress
//! (`domain::stop`, specs/Stop.tla), and it ends the call for the guard.
//! The owner also tells it of the stop at once, so a call waiting for the
//! screen (for an app to read its input, for a window, for the browser)
//! ends then, not when the wait would have.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use domain::SessionId;
use domain::limits::{Refusal as LimitRefusal, normalize_site};
use domain::profiles::ProfileName;
use domain::stop::{Effect, Event};
use ports::{
    Action, AppCommand, BoxFuture, BrowserTab, Control, ControlTarget, CropPatch, DownloadInfo,
    InputGate, Launched, OpenedPage, Png, PressedControl, ReadTextQuery, Screen, ScreenError,
    ScreenProcess, TabSelector, WaitCondition, WaitOutcome, WebPage, WindowInfo,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::limits::LimitsFile;

use super::Msg;
use super::profiles::Browse;
use super::stops::STOPPED_DURING;
use super::takeover::TOOK_OVER;

pub(super) struct Pass {
    id: SessionId,
    /// The call's number in its session.
    call: u64,
    screen: Arc<dyn ScreenProcess>,
    limits: Arc<LimitsFile>,
    tx: mpsc::UnboundedSender<Msg>,
    /// The call was told to abort: it gives no more input.
    stopped: AtomicBool,
    /// The call has stepped its `Finish` or `Abort`: the session's call in
    /// progress is no longer this one, so it steps nothing more.
    over: AtomicBool,
    /// It waited for the user to hand the screen back.
    took_over: bool,
    /// Cancelled by the owner when the user stops the call.
    stop: CancellationToken,
}

impl Pass {
    pub(super) fn new(
        id: SessionId,
        call: u64,
        screen: Arc<dyn ScreenProcess>,
        limits: Arc<LimitsFile>,
        tx: mpsc::UnboundedSender<Msg>,
        took_over: bool,
        stop: CancellationToken,
    ) -> Self {
        Self {
            id,
            call,
            screen,
            limits,
            tx,
            stopped: AtomicBool::new(false),
            over: AtomicBool::new(false),
            took_over,
            stop,
        }
    }

    /// Steps the call's `event` in the owner's `Stops`; whether it may give
    /// its input. `Effect::Abort` stops the call.
    async fn step(&self, event: fn(SessionId) -> Event<SessionId>) -> bool {
        if self.over.load(Ordering::SeqCst) {
            return false;
        }
        let (reply, answer) = oneshot::channel();
        if self.tx.send(Msg::Input(event(self.id), reply)).is_err() {
            return false;
        }
        let effects = answer.await.unwrap_or_default();
        if effects.contains(&Effect::Abort(self.id)) {
            self.stopped.store(true, Ordering::SeqCst);
        }
        effects.contains(&Effect::Give(self.id))
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst) || self.stop.is_cancelled()
    }

    /// Runs `work` until it is done or the user stops the call. Stopped, the
    /// call ends at once and `work` finishes on its own, giving no input (an
    /// app it started was started before the stop; a page opens only if the
    /// stop comes after): cut off halfway, it would leave the screen's pipe
    /// mid-answer.
    async fn unless_stopped<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, ScreenError>> + Send + 'static,
    ) -> Result<T, ScreenError> {
        let work = tokio::spawn(work);
        tokio::select! {
            done = work => done.unwrap_or_else(|e| Err(ScreenError(format!("the call failed: {e}")))),
            () = self.stop.cancelled() => {
                self.abort().await;
                Err(self.refused())
            }
        }
    }

    /// A stopped call has released what it held: it is over.
    async fn abort(&self) {
        if self.is_stopped() {
            self.step(Event::Abort).await;
            self.over.store(true, Ordering::SeqCst);
        }
    }

    /// The profile the session's browser runs on, the call naming
    /// `profile` or none, as the owner decides; or why the page can't open.
    async fn profile(&self, profile: Option<ProfileName>) -> Browse {
        let (reply, answer) = oneshot::channel();
        let stopping = || "hypr-computer's daemon is stopping.".to_owned();
        self.tx
            .send(Msg::Browse(self.id, profile, reply))
            .map_err(|_| stopping())?;
        answer.await.map_err(|_| stopping())?
    }

    fn refused(&self) -> ScreenError {
        ScreenError("the call was stopped".to_owned())
    }
}

impl InputGate for Pass {
    fn ask(&self, holds: bool) -> BoxFuture<'_, bool> {
        let event = if holds { Event::Press } else { Event::Move };
        Box::pin(async move { !self.is_stopped() && self.step(event).await })
    }

    fn released(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.step(Event::Release).await;
        })
    }

    fn stopped(&self) -> bool {
        self.is_stopped()
    }
}

impl Screen for Pass {
    // FORK PATCH: #2: the stop switch, for input that doesn't go to the agent's screen.
    fn allow_input(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let allowed = self.ask(false).await;
            self.abort().await;
            allowed
        })
    }

    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.screenshot().await
        })
    }

    fn act(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            let acted = self.screen.act_gated(action, self).await;
            self.abort().await;
            acted
        })
    }

    fn act_fast(&self, action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            let acted = self.screen.act_fast_gated(action, self).await;
            self.abort().await;
            acted
        })
    }

    fn settles_actions(&self) -> bool {
        self.screen.settles_actions()
    }

    fn reference_crop(
        &self,
        x: u32,
        y: u32,
        side: u32,
    ) -> BoxFuture<'_, Result<Option<CropPatch>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.reference_crop(x, y, side).await
        })
    }

    /// Starting an app changes the screen as an input does, so it is asked
    /// for as one.
    fn launch(&self, app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async move {
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let screen = self.screen.clone();
            self.unless_stopped(async move { screen.launch(app).await })
                .await
        })
    }

    /// Opening a page changes the screen as an input does, so it is asked
    /// for as one. Also verifies the landing URL after redirects against site limits.
    fn open_page(&self, mut page: WebPage) -> BoxFuture<'_, Result<OpenedPage, ScreenError>> {
        Box::pin(async move {
            (page.profile, page.lock) = match self.profile(page.profile).await {
                Ok(Some((name, lock))) => (Some(name), Some(lock)),
                Ok(None) => (None, None),
                Err(why) => return Err(ScreenError(why)),
            };
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let screen = self.screen.clone();
            let gate = Arc::new(Stop(self.stop.clone()));
            let opened = self
                .unless_stopped(async move { screen.open_page_gated(page, gate).await })
                .await?;
            let is_web = ["http://", "https://"].iter().any(|scheme| {
                opened
                    .url
                    .get(..scheme.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
            });
            if is_web {
                let host = normalize_site(&opened.url).unwrap_or_default();
                let now = SystemTime::now();
                if !self.limits.load(now).allows_site(&host, now) {
                    return Err(ScreenError(LimitRefusal::Site { host }.to_string()));
                }
            }
            Ok(opened)
        })
    }

    fn front_app(&self) -> BoxFuture<'_, Option<String>> {
        self.screen.front_app()
    }

    fn tabs(&self) -> BoxFuture<'_, Result<Vec<BrowserTab>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.tabs().await
        })
    }

    fn switch_tab(
        &self,
        selector: TabSelector,
        close: bool,
    ) -> BoxFuture<'_, Result<BrowserTab, ScreenError>> {
        Box::pin(async move {
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let screen = self.screen.clone();
            let gate = Arc::new(Stop(self.stop.clone()));
            self.unless_stopped(async move { screen.switch_tab_gated(selector, close, gate).await })
                .await
        })
    }

    fn windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.windows().await
        })
    }

    fn focus_window(&self, id: u64) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async move {
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let focused = self.screen.focus_window_gated(id, self).await;
            self.abort().await;
            focused
        })
    }

    fn controls(
        &self,
        find: Option<String>,
        role: Option<String>,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.controls(find, role).await
        })
    }

    fn controls_limited(
        &self,
        find: Option<String>,
        role: Option<String>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Option<Vec<Control>>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.controls_limited(find, role, limit).await
        })
    }

    fn read_text(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.read_text().await
        })
    }

    fn read_text_query<'a>(
        &'a self,
        query: &'a ReadTextQuery,
    ) -> BoxFuture<'a, Result<Option<String>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            self.screen.read_text_query(query).await
        })
    }

    fn read_clipboard(&self) -> BoxFuture<'_, Result<Option<String>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            let screen = self.screen.clone();
            self.unless_stopped(async move { screen.read_clipboard().await })
                .await
        })
    }

    fn set_clipboard(&self, text: &str) -> BoxFuture<'_, Result<(), ScreenError>> {
        let text = text.to_owned();
        Box::pin(async move {
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let screen = self.screen.clone();
            self.unless_stopped(async move { screen.set_clipboard(&text).await })
                .await
        })
    }

    fn press_control(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(async move {
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let pressed = self
                .screen
                .press_control_gated(target, text, enter, self)
                .await;
            self.abort().await;
            pressed
        })
    }

    fn press_control_fast(
        &self,
        target: ControlTarget,
        text: Option<String>,
        enter: bool,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(async move {
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let pressed = self
                .screen
                .press_control_fast_gated(target, text, enter, self)
                .await;
            self.abort().await;
            pressed
        })
    }

    fn upload_files(
        &self,
        target: ControlTarget,
        files: Vec<String>,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        Box::pin(async move {
            if !self.ask(false).await {
                self.abort().await;
                return Err(self.refused());
            }
            let uploaded = self.screen.upload_files_gated(target, files, self).await;
            self.abort().await;
            uploaded
        })
    }

    fn downloads(&self, wait: Duration) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            let screen = self.screen.clone();
            let gate = Arc::new(Stop(self.stop.clone()));
            self.unless_stopped(async move { screen.downloads_gated(wait, gate.as_ref()).await })
                .await
        })
    }

    fn wait_for(
        &self,
        condition: WaitCondition,
    ) -> BoxFuture<'_, Result<WaitOutcome, ScreenError>> {
        Box::pin(async move {
            if self.is_stopped() {
                return Err(self.refused());
            }
            let screen = self.screen.clone();
            let gate = Arc::new(Stop(self.stop.clone()));
            self.unless_stopped(
                async move { screen.wait_for_gated(condition, gate.as_ref()).await },
            )
            .await
        })
    }

    fn end_call(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            // A call that failed holding something can't release it any more:
            // its screen broke.
            for event in [Event::Release, Event::Finish] {
                if !self.is_stopped() {
                    self.step(event).await;
                }
            }
            self.abort().await;
            self.over.store(true, Ordering::SeqCst);
            self.is_stopped().then(|| STOPPED_DURING.to_owned())
        })
    }

    fn note(&self) -> Option<String> {
        self.took_over.then(|| TOOK_OVER.to_owned())
    }
}

/// The gate of work a stopped call left to finish on its own: it gives no
/// more input.
struct Stop(CancellationToken);

impl InputGate for Stop {
    fn ask(&self, _holds: bool) -> BoxFuture<'_, bool> {
        Box::pin(async move { !self.0.is_cancelled() })
    }

    fn released(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn stopped(&self) -> bool {
        self.0.is_cancelled()
    }
}

impl Drop for Pass {
    /// A call that never ended (its task panicked, or nobody took the pass)
    /// mustn't keep its session's next calls waiting.
    fn drop(&mut self) {
        if !self.over.load(Ordering::SeqCst) {
            let _ = self.tx.send(Msg::Dropped(self.id, self.call));
        }
    }
}
