//! Taking over an agent's screen (`domain::takeover`, specs/TakeOver.tla):
//! the user's input in its live view, `hypr-computer give`, and the agent's
//! tool call that waits meanwhile.
//!
//! With stop (`stops.rs`): a stopped agent's calls are refused at once,
//! taken over or not, and a call waiting on a take-over is refused when its
//! agent is stopped. A stop doesn't hand the screen back: the user keeps it.

use std::time::Duration;

use domain::SessionId;
use domain::control::Reply;
use domain::stop::{self, Run};
use domain::takeover::{Call, Effect, Event, Key, Request};
use domain::view::{ViewState, title};
use ports::{TakeOverOutcome, UserInput, ViewNotice};
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::stops::stopped;
use super::{Msg, News, PendingCall, State, TakeOverRequest};

/// What the first call let through after a take-over tells the agent: the
/// one that waited, or, if a stop refused that one, the next.
pub(super) const TOOK_OVER: &str = "The user took over your screen while this call waited, and \
     has handed it back: what is on it may have changed since you last looked.";

impl State {
    pub(super) fn takeover_connect(&mut self, id: SessionId) {
        self.takeovers.step(Event::Connect(id));
    }

    pub(super) fn takeover_disconnect(&mut self, id: SessionId) {
        let effects = self.takeovers.step(Event::Disconnect(id));
        self.take_over_effects(effects);
    }

    /// Reports the user's input in session `id`'s view to the owner, in
    /// order, until its screen can report no more.
    pub(super) fn watch_user(&mut self, id: SessionId) {
        let Some(screen) = self.screen(id) else {
            return;
        };
        let tx = self.tx.clone();
        tokio::spawn(async move {
            while let Some(input) = screen.user_input().await {
                if tx.send(super::Msg::User(id, input)).is_err() {
                    return;
                }
            }
        });
    }

    /// The user gave `input` in session `id`'s view: it goes to the screen
    /// only if the take-over says so.
    pub(super) fn user_input(&mut self, id: SessionId, input: UserInput) {
        if matches!(input, UserInput::ViewClosed) {
            info!("{id}: live view closed");
            if matches!(
                self.views.get(id),
                Some(ViewState::Open | ViewState::Opening)
            ) && let Some(live) = self.sessions.data_mut(id)
                && !live.releasing_view
            {
                live.view_closed = true;
            }
            return;
        }
        let event = match input {
            UserInput::Click => Event::Click(id),
            UserInput::Key { escape } => {
                Event::Key(id, if escape { Key::Escape } else { Key::Other })
            }
            UserInput::Other => Event::Pointer(id),
            UserInput::ViewClosed => return,
        };
        let effects = self.takeovers.step(event);
        let notice = if effects.contains(&Effect::Forward(id)) {
            ViewNotice::Forward
        } else {
            ViewNotice::Drop
        };
        self.tell(id, notice);
        self.take_over_effects(effects);
    }

    /// `hypr-computer give`.
    pub(super) fn give(&mut self, reply: oneshot::Sender<Reply>) {
        let Some(id) = self.takeovers.taken() else {
            let _ = reply.send(Reply::Refused(
                "No agent's screen is taken over: there is nothing to give back.".to_owned(),
            ));
            return;
        };
        let effects = self.takeovers.step(Event::Give);
        let _ = reply.send(Reply::Done(format!(
            "Gave {} its screen back.",
            self.title(id)
        )));
        self.take_over_effects(effects);
    }

    /// Handles `request_takeover` from an admitted tool call on session `id`.
    pub(super) fn request_takeover(
        &mut self,
        id: SessionId,
        reason: String,
        timeout: Duration,
        reply: oneshot::Sender<Result<TakeOverOutcome, String>>,
    ) {
        if self.stops.get(id).is_some_and(|s| s.run != Run::Running) {
            let _ = reply.send(Ok(TakeOverOutcome::Stopped));
            return;
        }
        match self.views.get(id) {
            Some(ViewState::Open | ViewState::Opening) => {
                self.reopen_closed_view(id);
            }
            Some(ViewState::Waiting) => {
                let _ = reply.send(Err(
                    "Cannot request takeover: no live-view slot is open for this session."
                        .to_owned(),
                ));
                return;
            }
            _ => {
                let why = self
                    .sessions
                    .data(id)
                    .and_then(|live| live.view_failed.clone())
                    .unwrap_or_else(|| "no live view is available on this desktop".to_owned());
                let _ = reply.send(Err(format!(
                    "Cannot request takeover: this session has no live view ({why})."
                )));
                return;
            }
        }
        // `request_takeover` gives no screen input while waiting: end its
        // `Running` slot in `TakeOvers` so the user can take over immediately.
        let finish_effects = self.takeovers.step(Event::Finish(id));
        self.take_over_effects(finish_effects);
        let req_effects = self.takeovers.step(Event::RequestTakeOver(id));
        self.take_over_effects(req_effects);

        match self.takeovers.request(id) {
            Some(Request::Pending) => {
                self.next_takeover_req = self.next_takeover_req.wrapping_add(1);
                let req_id = self.next_takeover_req;
                let effective = self.takeover_timeout_override.unwrap_or(timeout);
                let deadline = self.clock.now() + effective;
                if let Some(live) = self.sessions.data_mut(id) {
                    live.takeover_request = Some(TakeOverRequest {
                        req_id,
                        reason: reason.clone(),
                        deadline,
                        reply,
                    });
                }
                info!("{id}: waiting for user takeover ({reason})");
                self.takeover_notice_connect(id, req_id, &reason);
            }
            Some(Request::Active) => {
                // User already took over in a race just before this request reached the owner.
                self.next_takeover_req = self.next_takeover_req.wrapping_add(1);
                let req_id = self.next_takeover_req;
                let deadline = self.clock.now() + timeout;
                if let Some(live) = self.sessions.data_mut(id) {
                    live.takeover_request = Some(TakeOverRequest {
                        req_id,
                        reason,
                        deadline,
                        reply,
                    });
                }
                info!("{id}: joined active user takeover");
            }
            _ => {
                let _ = reply.send(Err("Cannot request takeover right now.".to_owned()));
            }
        }
    }

    /// Expires any pending takeover request whose timeout has elapsed.
    pub(super) fn expire_takeover_requests(&mut self) {
        let now = self.clock.now();
        let expired: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(id, live)| {
                live.takeover_request
                    .as_ref()
                    .is_some_and(|req| now >= req.deadline)
                    && self.takeovers.request(*id) == Some(Request::Pending)
            })
            .map(|(id, _)| id)
            .collect();
        for id in expired {
            info!("{id}: takeover request timed out");
            let effects = self.takeovers.step(Event::TimeoutRequest(id));
            self.take_over_effects(effects);
        }
    }

    /// Aborts a pending takeover request if the session's live view fails to open.
    pub(super) fn abort_takeover_request_on_view_fail(&mut self, id: SessionId, why: &str) {
        if let Some(req) = self
            .sessions
            .data_mut(id)
            .and_then(|live| live.takeover_request.take())
        {
            self.takeover_notice_end(id, req.req_id, "Takeover unavailable");
            let _ = self.takeovers.step(Event::StopRequest(id));
            let _ = req.reply.send(Err(format!(
                "Cannot request takeover: this session has no live view ({why})."
            )));
        }
    }

    /// Brings the user to the views workspace (reopening the view if closed)
    /// and focuses session `id`'s live view when they click "Take over" on a
    /// takeover notification.
    pub(super) fn show_view_for_takeover(&mut self, id: SessionId) {
        let view_title = self.title(id);
        let reopen = self.sessions.data_mut(id).and_then(|live| {
            let was_closed = std::mem::take(&mut live.view_closed);
            if !was_closed {
                return None;
            }
            Some((title(live.name.as_deref()?, id), live.screen.clone()?))
        });
        let desktop = self.desktop.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Some((reopen_title, screen)) = reopen {
                let reopened = match desktop.place_views().await {
                    Ok(()) => screen
                        .open_view(reopen_title)
                        .await
                        .map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                };
                if let Err(why) = reopened {
                    warn!("{id}: couldn't reopen live view for takeover: {why}");
                    let _ = tx.send(Msg::Screen(id, News::ViewReopenFailed));
                }
            }
            if let Err(e) = desktop.focus_view(&view_title).await {
                warn!("{id}: couldn't show live views for takeover: {e}");
            }
        });
    }

    /// Does what the take-over's effects say, but `Admit`, `Wait` and
    /// `Forward`, which the caller answers.
    pub(super) fn take_over_effects(&mut self, effects: Vec<Effect<SessionId>>) {
        for effect in effects {
            match effect {
                Effect::TakenOver(id) => {
                    info!("{id}: the user took over its screen");
                    let pending_req = self.sessions.data_mut(id).and_then(|live| {
                        live.taken_over = true;
                        live.takeover_request.as_ref().map(|req| req.req_id)
                    });
                    self.tell(id, ViewNotice::TakenOver);
                    if let Some(req_id) = pending_req {
                        self.takeover_notice_end(id, req_id, "Takeover active");
                    }
                }
                Effect::Given(id) => {
                    info!("{id}: the user handed its screen back");
                    let now = self.clock.now();
                    if let Some(live) = self.sessions.data_mut(id) {
                        live.last_activity = now;
                    }
                    self.tell(id, ViewNotice::Given);
                }
                Effect::RequestDone(id) => {
                    info!("{id}: takeover request completed on handback");
                    let req = self.sessions.data_mut(id).and_then(|live| {
                        live.taken_over = false;
                        live.takeover_request.take()
                    });
                    if let Some(req) = req {
                        let req_id = req.req_id;
                        let _ = req.reply.send(Ok(TakeOverOutcome::HandedBack));
                        self.takeover_notice_end(id, req_id, "Takeover ended");
                    }
                }
                Effect::RequestDeclined(id) => {
                    info!("{id}: user declined takeover request");
                    let req = self
                        .sessions
                        .data_mut(id)
                        .and_then(|live| live.takeover_request.take());
                    if let Some(req) = req {
                        let req_id = req.req_id;
                        let _ = req.reply.send(Ok(TakeOverOutcome::Declined));
                        self.takeover_notice_end(id, req_id, "Takeover declined");
                    }
                }
                Effect::RequestTimedOut(id) => {
                    let req = self
                        .sessions
                        .data_mut(id)
                        .and_then(|live| live.takeover_request.take());
                    if let Some(req) = req {
                        let req_id = req.req_id;
                        let _ = req.reply.send(Ok(TakeOverOutcome::TimedOut));
                        self.takeover_notice_end(id, req_id, "Takeover timed out");
                    }
                }
                Effect::RequestStopped(id) => {
                    info!("{id}: takeover request aborted by stop");
                    let req = self
                        .sessions
                        .data_mut(id)
                        .and_then(|live| live.takeover_request.take());
                    if let Some(req) = req {
                        let req_id = req.req_id;
                        let _ = req.reply.send(Ok(TakeOverOutcome::Stopped));
                        self.takeover_notice_end(id, req_id, "Takeover stopped");
                    }
                }
                Effect::Resume(id) => self.resume(id),
                Effect::Admit(_) | Effect::Wait(_) | Effect::Forward(_) => {}
            }
        }
    }

    /// The tool call of session `id` that waited runs now. One that is no
    /// longer there is over at once.
    fn resume(&mut self, id: SessionId) {
        let held = self.sessions.data_mut(id).and_then(|live| live.held.take());
        let admission = held.map(|call| (call.reply, self.serve(id, call.needs_view)));
        match admission {
            Some((reply, Ok(screen))) => {
                let admission = self.pass(id, screen);
                // A caller that went away drops its pass, which ends its call.
                let _ = reply.send(admission);
            }
            Some((reply, Err(why))) => {
                let _ = reply.send(Err(why));
            }
            None => {}
        }
        // A call that is no longer there is over; the next one may go.
        self.after_stop_step();
    }

    /// A tool call of session `id` the take-over holds, unanswered.
    pub(super) fn hold(&mut self, id: SessionId, call: PendingCall) {
        info!("{id}: a tool call waits: the user has its screen");
        if let Some(live) = self.sessions.data_mut(id) {
            live.held = Some(call);
        }
    }

    /// Ends, in the take-over, every call `Stops` has ended; and refuses
    /// the held calls of agents that were stopped.
    pub(super) fn finish_calls(&mut self) {
        let ids: Vec<SessionId> = self.sessions.iter().map(|(id, _)| id).collect();
        for id in ids {
            let stop = self.stops.get(id);
            if stop.is_some_and(|s| s.run != Run::Running)
                && let Some(call) = self.sessions.data_mut(id).and_then(|live| live.held.take())
            {
                let _ = call.reply.send(Err(stopped()));
            }
            if stop.is_some_and(|s| s.run != Run::Running)
                && let Some(live) = self.sessions.data_mut(id)
            {
                for call in live.starting_waiters.drain(..) {
                    let _ = call.reply.send(Err(stopped()));
                }
            }
            if stop.is_some_and(|s| s.run != Run::Running)
                && self
                    .sessions
                    .data(id)
                    .is_some_and(|live| live.takeover_request.is_some())
            {
                let effects = self.takeovers.step(Event::StopRequest(id));
                self.take_over_effects(effects);
            }
            let running = self
                .takeovers
                .get(id)
                .is_some_and(|t| t.call == Call::Running);
            if running && stop.is_none_or(|s| s.call == stop::Call::Idle) {
                let effects = self.takeovers.step(Event::Finish(id));
                self.take_over_effects(effects);
            }
        }
    }

    fn tell(&mut self, id: SessionId, notice: ViewNotice) {
        if let Some(screen) = self.screen(id) {
            screen.tell_view(notice);
        }
    }

    /// "alpha (session 1)".
    pub(super) fn title(&self, id: SessionId) -> String {
        let name = self
            .sessions
            .iter()
            .find(|(i, _)| *i == id)
            .and_then(|(_, live)| live.name.clone())
            .unwrap_or_default();
        title(&name, id)
    }
}
