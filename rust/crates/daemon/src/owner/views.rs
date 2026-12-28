//! Live views: each session's screen opens as a window on the user's desktop
//! once the screen is ready and the agent has said its name, [`LIMIT`] at a
//! time, and `hypr-computer watch` takes the user to them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use domain::SessionId;
use domain::control::Reply;
use domain::stop;
use domain::takeover;
use domain::view::{Effect, Event, LIMIT, ViewState, title};
use ports::ScreenProcess;
use tokio::sync::oneshot;
use tracing::{info, warn};

use super::{Msg, News, State};

impl State {
    pub(super) fn introduce(&mut self, id: SessionId, name: String) {
        let now = self.clock.now();
        if let Some(live) = self.sessions.data_mut(id) {
            live.name = Some(name);
            live.last_activity = now;
        }
        self.step_view(Event::Named(id));
    }

    /// Steps the views with `event` (`domain::view`, specs/Views.tla) and
    /// does what that says.
    pub(super) fn step_view(&mut self, event: Event<SessionId>) {
        for effect in self.views.step(event) {
            match effect {
                Effect::Open(id) => self.open_view(id),
                Effect::Wait(id) => warn!(
                    "{id}: no live view: at most {LIMIT} agents are shown at once; it gets one \
                     when another agent's session ends"
                ),
            }
        }
    }

    /// Opens session `id`'s view, placed first, and steps the views with how
    /// that went.
    fn open_view(&mut self, id: SessionId) {
        let Some(live) = self.sessions.data_mut(id) else {
            return;
        };
        let (Some(name), Some(screen)) = (&live.name, &live.screen) else {
            self.view_opened(id, Err("its session has no screen".to_owned()));
            return;
        };
        let title = title(name, id);
        let (screen, desktop) = (screen.clone(), self.desktop.clone());
        self.report(id, async move {
            // Placed first, so it never opens in the user's way.
            let opened = match desktop.place_views().await {
                Ok(()) => screen.open_view(title).await.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            News::View(opened)
        });
    }

    pub(super) fn view_opened(&mut self, id: SessionId, opened: Result<(), String>) {
        match opened {
            Ok(()) => {
                if self.views.get(id) != Some(ViewState::Opening) {
                    if let Some(screen) = self.screen(id) {
                        tokio::spawn(async move {
                            let _ = screen.close_view().await;
                        });
                    }
                    return;
                }
                info!("{id}: live view open");
                let now = self.clock.now();
                if let Some(live) = self.sessions.data_mut(id) {
                    live.last_activity = now;
                }
                self.step_view(Event::Opened(id));
            }
            Err(why) => {
                if self.views.get(id) != Some(ViewState::Opening) {
                    return;
                }
                warn!("{id}: no live view: {why}");
                self.abort_takeover_request_on_view_fail(id, &why);
                if let Some(live) = self.sessions.data_mut(id) {
                    live.view_failed = Some(why);
                }
                self.step_view(Event::Failed(id));
            }
        }
    }

    /// Ensures session `id` has (or is queued for) a live view before serving a
    /// normal tool call: silently re-acquires a slot if previously released
    /// (#254), or silently reopens a user-closed view (#253).
    pub(super) fn ensure_view(&mut self, id: SessionId) {
        match self.views.get(id) {
            Some(ViewState::NotAsked) => self.step_view(Event::Need(id)),
            Some(ViewState::Open) => self.reopen_closed_view(id),
            _ => {}
        }
    }

    /// Releases session `id`'s Workspace 10 live-view slot (explicitly via
    /// `release_screen` when `reply` is `Some`, or automatically on idle when
    /// `reply` is `None`), closing the desktop window first so a promoted
    /// waiting agent never overlaps above `LIMIT`.
    pub(super) fn release_view(
        &mut self,
        id: SessionId,
        reply: Option<oneshot::Sender<Result<(), String>>>,
    ) {
        let shown = matches!(
            self.views.get(id),
            Some(ViewState::Open | ViewState::Opening)
        );
        let Some(live) = self.sessions.data_mut(id) else {
            if let Some(reply) = reply {
                let _ = reply.send(Ok(()));
            }
            return;
        };
        if let Some(reply) = reply {
            live.release_waiters.push(reply);
        }
        if live.releasing_view {
            return;
        }
        live.view_closed = false;
        if shown && let Some(screen) = live.screen.clone() {
            let idle_gen = live.release_waiters.is_empty().then_some(live.activity_gen);
            live.releasing_view = true;
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let _ = screen.close_view().await;
                let _ = tx.send(Msg::ViewReleased { id, idle_gen });
            });
            return;
        }
        let waiters = std::mem::take(&mut live.release_waiters);
        self.step_view(Event::Release(id));
        for reply in waiters {
            let _ = reply.send(Ok(()));
        }
    }

    /// Completes a daemon-initiated view close, freeing the slot and promoting
    /// the longest-waiting session immediately.
    pub(super) fn finish_release_view(&mut self, id: SessionId, idle_gen: Option<u64>) {
        let Some(live) = self.sessions.data_mut(id) else {
            return;
        };
        live.releasing_view = false;
        live.view_closed = false;
        let waiters = std::mem::take(&mut live.release_waiters);
        let became_active = waiters.is_empty() && idle_gen.is_some_and(|g| live.activity_gen != g);
        info!("{id}: live view slot released");
        self.step_view(Event::Release(id));
        if became_active {
            self.step_view(Event::Need(id));
        }
        for reply in waiters {
            let _ = reply.send(Ok(()));
        }
    }

    fn idle_release_eligible(&self, id: SessionId) -> bool {
        if self.views.get(id) != Some(ViewState::Open) {
            return false;
        }
        let Some(live) = self.sessions.data(id) else {
            return false;
        };
        if live.releasing_view
            || !live.waiting.is_empty()
            || live.held.is_some()
            || live.takeover_request.is_some()
        {
            return false;
        }
        let idle_call = self
            .stops
            .get(id)
            .is_none_or(|s| s.call == stop::Call::Idle);
        let agent_control = self
            .takeovers
            .get(id)
            .is_none_or(|t| t.control == takeover::Control::Agent);
        idle_call && agent_control
    }

    /// Time until the most-idle shown session becomes eligible for automatic
    /// handoff while at least one session is waiting for a slot.
    pub(super) fn next_idle_release(&self, now: Instant) -> Option<Duration> {
        if self.views.waiting().is_empty() {
            return None;
        }
        let mut soonest: Option<Duration> = None;
        for id in self.views.shown() {
            if self.idle_release_eligible(id)
                && let Some(live) = self.sessions.data(id)
            {
                let elapsed = now.saturating_duration_since(live.last_activity);
                let remaining = self.idle_release.saturating_sub(elapsed);
                soonest = Some(match soonest {
                    Some(cur) => cur.min(remaining),
                    None => remaining,
                });
            }
        }
        soonest
    }

    /// Hands off idle shown sessions' live-view slots to waiting sessions.
    pub(super) fn release_idle_views(&mut self) {
        let waiting = self.views.waiting().len();
        if waiting == 0 {
            return;
        }
        let now = self.clock.now();
        let mut idle: Vec<(SessionId, Instant)> = self
            .views
            .shown()
            .into_iter()
            .filter(|&id| self.idle_release_eligible(id))
            .filter_map(|id| {
                let last = self.sessions.data(id)?.last_activity;
                (now.saturating_duration_since(last) >= self.idle_release).then_some((id, last))
            })
            .collect();
        idle.sort_by_key(|&(_, last)| last);
        for (id, _) in idle.into_iter().take(waiting) {
            info!("{id}: releasing idle live-view slot for waiting agent");
            self.release_view(id, None);
        }
    }

    /// Silently reopens session `id`'s live view on the views workspace if the
    /// user closed it (or the desktop disconnected it) earlier in this session
    /// (#253), so subsequent tool calls don't run invisibly offscreen.
    pub(super) fn reopen_closed_view(&mut self, id: SessionId) {
        if self.views.get(id) != Some(ViewState::Open) {
            return;
        }
        let Some(live) = self.sessions.data_mut(id) else {
            return;
        };
        if !live.view_closed {
            return;
        }
        let (Some(name), Some(screen)) = (&live.name, &live.screen) else {
            return;
        };
        live.view_closed = false;
        let title = title(name, id);
        let (screen, desktop, tx) = (screen.clone(), self.desktop.clone(), self.tx.clone());
        tokio::spawn(async move {
            let reopened = match desktop.place_views().await {
                Ok(()) => screen.open_view(title).await.map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            match reopened {
                Ok(()) => info!("{id}: live view reopened"),
                Err(why) => {
                    warn!("{id}: couldn't reopen live view: {why}");
                    let _ = tx.send(Msg::Screen(id, News::ViewReopenFailed));
                }
            }
        });
    }

    /// `hypr-computer watch`: takes the user to the views, and says whose
    /// they are. A view the desktop lost (it restarted, or the user closed
    /// the window) opens again first: opening an open view changes nothing.
    pub(super) fn watch(&mut self, reply: oneshot::Sender<Reply>) {
        let shown = self.views.shown();
        let shown: Vec<(SessionId, String, Arc<dyn ScreenProcess>, bool)> = self
            .sessions
            .iter()
            .filter(|(id, _)| shown.contains(id))
            .filter_map(|(id, live)| {
                Some((
                    id,
                    title(live.name.as_ref()?, id),
                    live.screen.clone()?,
                    live.view_closed,
                ))
            })
            .collect();
        if shown.is_empty() {
            let _ = reply.send(Reply::Refused(self.nothing_to_watch()));
            return;
        }
        for (id, _, _, was_closed) in &shown {
            if *was_closed && let Some(live) = self.sessions.data_mut(*id) {
                live.view_closed = false;
            }
        }
        let waiting = self.views.waiting().len();
        let desktop = self.desktop.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if desktop.place_views().await.is_ok() {
                for (id, title, screen, was_closed) in &shown {
                    if let Err(e) = screen.open_view(title.clone()).await {
                        warn!("{title}: its live view didn't open again: {e}");
                        if *was_closed {
                            let _ = tx.send(Msg::Screen(*id, News::ViewReopenFailed));
                        }
                    }
                }
            } else {
                for (id, _, _, was_closed) in &shown {
                    if *was_closed {
                        let _ = tx.send(Msg::Screen(*id, News::ViewReopenFailed));
                    }
                }
            }
            let titles: Vec<String> = shown.into_iter().map(|(_, title, _, _)| title).collect();
            let answer = match desktop.show_views().await {
                Ok(place) => Reply::Done(format!(
                    "Showing {} on {place}.{}",
                    and_list(&titles),
                    not_shown(waiting)
                )),
                Err(e) => Reply::Refused(format!("Can't show the agents' screens: {e}.")),
            };
            let _ = reply.send(answer);
        });
    }

    fn nothing_to_watch(&self) -> String {
        if self.sessions.open_count() == 0 {
            return "No agent is working, so there is nothing to watch.".to_owned();
        }
        let failed = self
            .sessions
            .iter()
            .find_map(|(_, live)| live.view_failed.clone());
        match failed {
            Some(why) => format!("No agent's screen can be shown: {why}."),
            None => "No agent's screen is ready to watch yet.".to_owned(),
        }
    }
}

/// "a", "a and b", "a, b and c".
pub(super) fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What the user isn't shown, if anything.
fn not_shown(waiting: usize) -> String {
    match waiting {
        0 => String::new(),
        1 => format!(" 1 more agent isn't shown: at most {LIMIT} are shown at once."),
        n => format!(" {n} more agents aren't shown: at most {LIMIT} are shown at once."),
    }
}
