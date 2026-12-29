//! The notice that tells the user an agent is at work (`domain::notice`,
//! specs/Notice.tla): one desktop notification per session, once its agent
//! has said its name, naming it as its live view does. OK on it lets the
//! agent go on; Stop stops that agent, as `hypr-computer stop <agent>` does.
//! When the session ends, a short-lived "done" takes its place: closing it
//! wouldn't do, as Omarchy's shell keeps a notification its sender closed on
//! screen.

use std::collections::BTreeMap;
use std::time::Duration;

use domain::SessionId;
use domain::notice::{Answer, Effect, Event, Notice};
use domain::stop;
use domain::takeover;
use domain::view::{agent_name, title};
use ports::{Heard, Notification};
use tracing::{info, warn};

use super::{Msg, State, Vouched};

/// How long the notification service has to show a notice before the host
/// desktop shows its own. The service may still answer after.
const ANSWER_TIME: Duration = Duration::from_secs(3);

/// How long "done" stays on screen.
const DONE_MS: u32 = 4000;

/// The agents of the sessions `Notices` still knows, as their notices name
/// them: a session's name is still needed once it has gone.
pub(super) type Labels = BTreeMap<SessionId, Label>;

/// A session as its notices name it.
#[derive(Default)]
pub(super) struct Label {
    /// "alpha (session 1)", as everywhere else.
    identity: String,
    /// FORK PATCH: #8: "alpha is testing openbot (session 1)".
    summary: String,
    /// FORK PATCH: #8
    project: Option<String>,
    /// FORK PATCH: #8
    vouched: Vouched,
    /// FORK PATCH: #8: the notice asked for doesn't name the project yet.
    stale: bool,
}

impl Label {
    fn new(name: &str, id: SessionId, project: Option<String>, vouched: Vouched) -> Self {
        let testing = project
            .as_deref()
            .map_or_else(String::new, |p| format!(" {p}"));
        Self {
            identity: title(name, id),
            summary: format!(
                "{} is testing{testing} (session {})",
                agent_name(name),
                id.get()
            ),
            project,
            vouched,
            stale: false,
        }
    }
}

/// Display details kept for an active or ending takeover-request notification.
pub(super) struct TakeOverNoticeInfo {
    label: String,
    reason: String,
    done_title: String,
}

impl State {
    /// Session `id`'s agent has said its name: its notice is asked for.
    pub(super) fn notice_connect(&mut self, id: SessionId) {
        let Some(name) = self
            .sessions
            .data_mut(id)
            .and_then(|live| live.name.clone())
        else {
            return;
        };
        let (project, vouched) = self
            .sessions
            .data_mut(id)
            .map(|live| (live.project.clone(), live.vouched))
            .unwrap_or_default();
        self.labels
            .entry(id)
            .or_insert_with(|| Label::new(&name, id, project, vouched));
        self.notice_step(Event::Connect(id));
    }

    /// FORK PATCH: #8: what session `id`'s agent is testing is now known: its
    /// notice says so, in place. One the user has answered stays gone.
    pub(super) fn notice_project(&mut self, id: SessionId) {
        let Some((name, Some(project), vouched)) = self
            .sessions
            .data_mut(id)
            .and_then(|live| Some((live.name.clone()?, live.project.clone(), live.vouched)))
        else {
            return;
        };
        let Some(label) = self.labels.get_mut(&id) else {
            return;
        };
        *label = Label::new(&name, id, Some(project), vouched);
        label.stale = true;
        self.refresh_notice(id);
    }

    /// FORK PATCH: #8: replaces a notice on screen that is out of date.
    fn refresh_notice(&mut self, id: SessionId) {
        let Some(Notice::Shown(note)) = self.notices.get(id) else {
            return;
        };
        if let Some(label) = self.labels.get_mut(&id)
            && label.stale
        {
            label.stale = false;
            let mut update = notice(label);
            update.replaces = Some(note);
            self.notifications.send(update);
        }
    }

    /// Session `id` is gone: its notice gives way to "done".
    pub(super) fn notice_disconnect(&mut self, id: SessionId) {
        self.notice_step(Event::Disconnect(id));
    }

    /// Starts the desktop notification for session `id`'s takeover request `req_id`.
    pub(super) fn takeover_notice_connect(&mut self, id: SessionId, req_id: u64, reason: &str) {
        let key = (id, req_id);
        self.takeover_notice_info.insert(
            key,
            TakeOverNoticeInfo {
                label: self.title(id),
                reason: reason.to_owned(),
                done_title: "Takeover ended".to_owned(),
            },
        );
        self.takeover_notice_step(Event::Connect(key));
    }

    /// Ends the desktop notification for session `id`'s takeover request `req_id`,
    /// replacing it with a short-lived notice if it is still shown on screen.
    pub(super) fn takeover_notice_end(&mut self, id: SessionId, req_id: u64, done_title: &str) {
        let key = (id, req_id);
        if let Some(info) = self.takeover_notice_info.get_mut(&key) {
            info.done_title = done_title.to_owned();
        }
        self.takeover_notice_step(Event::Disconnect(key));
    }

    /// The notification service didn't answer takeover notice `(id, req_id)` in time.
    pub(super) fn takeover_notice_timeout(&mut self, id: SessionId, req_id: u64) {
        self.takeover_notice_step(Event::Timeout((id, req_id)));
    }

    /// What the notification service did.
    pub(super) fn heard(&mut self, heard: Heard) {
        match heard {
            Heard::Shown(id, note) => {
                info!("{id}: notice shown");
                self.notice_step(Event::Shown(id, note));
                self.refresh_notice(id);
            }
            Heard::Failed(id, why) => {
                warn!("{id}: no notice: {why}");
                self.notice_step(Event::Failed(id));
            }
            Heard::TakeOverShown(id, req_id, note) => {
                info!("{id}: takeover notice shown");
                self.takeover_notice_step(Event::Shown((id, req_id), note));
            }
            Heard::TakeOverFailed(id, req_id, why) => {
                warn!("{id}: no takeover notice: {why}");
                self.takeover_notice_step(Event::Failed((id, req_id)));
            }
            Heard::Action(note, key) => match key.as_str() {
                "ok" => self.notice_step(Event::Answer(note, Answer::Ok)),
                "stop" => self.notice_step(Event::Answer(note, Answer::Stop)),
                "take_over" => self.takeover_notice_step(Event::Answer(note, Answer::TakeOver)),
                "cancel" => self.takeover_notice_step(Event::Answer(note, Answer::Cancel)),
                _ => {}
            },
            Heard::Closed(note) => {
                self.notice_step(Event::Answer(note, Answer::Closed));
                self.takeover_notice_step(Event::Answer(note, Answer::Closed));
            }
            Heard::Gone => {
                // Its notices went with it, and a new one reuses their ids:
                // they must never be taken for its own.
                warn!("the notification service went away, and the agents' notices with it");
                let shown: Vec<u32> = self
                    .labels
                    .keys()
                    .filter_map(|&id| match self.notices.get(id) {
                        Some(Notice::Shown(note)) => Some(note),
                        _ => None,
                    })
                    .collect();
                for note in shown {
                    self.notice_step(Event::Answer(note, Answer::Closed));
                }
                let shown_takeovers: Vec<u32> = self
                    .takeover_notice_info
                    .keys()
                    .filter_map(|&key| match self.takeover_notices.get(key) {
                        Some(Notice::Shown(note)) => Some(note),
                        _ => None,
                    })
                    .collect();
                for note in shown_takeovers {
                    self.takeover_notice_step(Event::Answer(note, Answer::Closed));
                }
            }

        }
    }

    /// The notification service didn't answer session `id`'s notice in time.
    pub(super) fn notice_timeout(&mut self, id: SessionId) {
        self.notice_step(Event::Timeout(id));
    }

    /// Whether a notice waits for the service's answer although its session or
    /// takeover request has ended: it must be replaced when the answer comes.
    pub(super) fn notices_pending(&self) -> bool {
        self.labels
            .keys()
            .any(|&id| self.notices.get(id) == Some(Notice::Ending))
            || self
                .takeover_notice_info
                .keys()
                .any(|&key| self.takeover_notices.get(key) == Some(Notice::Ending))
    }

    fn notice_step(&mut self, event: Event<SessionId, u32>) {
        for effect in self.notices.step(event) {
            match effect {
                Effect::Show(id) => {
                    let notice = notice(self.label(id));
                    self.notifications.show(id, notice);
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(ANSWER_TIME).await;
                        let _ = tx.send(Msg::NoticeTimeout(id));
                    });
                }
                Effect::Done(id, note) => {
                    info!("{id}: notice replaced by \"done\"");
                    let done = done(self.label(id), note);
                    self.notifications.send(done);
                }
                Effect::Stop(id) => {
                    // As `hypr-computer stop <agent>` does.
                    info!("Stopped {} from its notice.", self.identity(id));
                    self.stops.step(stop::Event::Stop(id));
                    self.release_stopped_buttons(&[id]);
                    self.after_stop_step();
                }
                Effect::TakeOver(_) | Effect::Cancel(_) => {}
                Effect::Host(id) => {
                    let (desktop, message) =
                        (self.desktop.clone(), host_notice(self.label(id), id));
                    tokio::spawn(async move {
                        match desktop.notify(message).await {
                            Ok(()) => info!("{id}: the desktop showed its notice"),
                            Err(e) => warn!(
                                "{id}: the user isn't told: the notification service didn't show \
                                 the notice, and the desktop can't show its own: {e}"
                            ),
                        }
                    });
                }
            }
        }
        let notices = &self.notices;
        self.labels.retain(|&id, _| notices.get(id).is_some());
    }

    fn label(&mut self, id: SessionId) -> &Label {
        self.labels.entry(id).or_default()
    }

    fn identity(&mut self, id: SessionId) -> &str {
        &self.label(id).identity
    }

    fn takeover_notice_step(&mut self, event: Event<(SessionId, u64), u32>) {
        for effect in self.takeover_notices.step(event) {
            match effect {
                Effect::Show((id, req_id)) => {
                    let Some(info) = self.takeover_notice_info.get(&(id, req_id)) else {
                        continue;
                    };
                    let notification = takeover_notice(&info.label, &info.reason);
                    self.notifications.show_takeover(id, req_id, notification);
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(ANSWER_TIME).await;
                        let _ = tx.send(Msg::TakeOverNoticeTimeout(id, req_id));
                    });
                }
                Effect::Done((id, req_id), note) => {
                    if let Some(info) = self.takeover_notice_info.get(&(id, req_id)) {
                        info!("{id}: takeover notice replaced");
                        self.notifications
                            .send(takeover_done(&info.done_title, &info.label, note));
                    }
                }
                Effect::Host((id, req_id)) => {
                    let Some(info) = self.takeover_notice_info.get(&(id, req_id)) else {
                        continue;
                    };
                    let message = host_takeover_notice(&info.label, &info.reason, id);
                    let desktop = self.desktop.clone();
                    tokio::spawn(async move {
                        match desktop.notify(message).await {
                            Ok(()) => info!("{id}: the desktop showed its takeover notice"),
                            Err(e) => warn!("{id}: couldn't show desktop takeover notice: {e}"),
                        }
                    });
                }
                Effect::TakeOver((id, req_id)) => {
                    let matches = self
                        .sessions
                        .data(id)
                        .and_then(|live| live.takeover_request.as_ref())
                        .is_some_and(|req| req.req_id == req_id);
                    if !matches {
                        continue;
                    }
                    info!("{id}: user clicked Take over on takeover notice");
                    self.show_view_for_takeover(id);
                    let effects = self.takeovers.step(takeover::Event::Take(id));
                    self.take_over_effects(effects);
                }
                Effect::Cancel((id, req_id)) => {
                    let matches = self
                        .sessions
                        .data(id)
                        .and_then(|live| live.takeover_request.as_ref())
                        .is_some_and(|req| req.req_id == req_id);
                    if !matches {
                        continue;
                    }
                    info!("{id}: user clicked Cancel on takeover notice");
                    let effects = self.takeovers.step(takeover::Event::CancelRequest(id));
                    self.take_over_effects(effects);
                }
                Effect::Stop(_) => {}
            }
        }
        let notices = &self.takeover_notices;
        self.takeover_notice_info
            .retain(|&key, _| notices.get(key).is_some());
    }
}

/// What a notice says under its title: only what the daemon knows to be so.
/// FORK PATCH: #8.
fn body(vouched: Vouched) -> String {
    let mut said = Vec::new();
    if vouched.known {
        said.push("OpenBot agent.");
    }
    // The desktop cuts a body off after about 80 characters, so the key to watch comes first.
    said.push("Watch with Super+0.");
    said.push(if vouched.desktop_input {
        "May also use your mouse and keyboard."
    } else {
        "Your mouse and keyboard are not used."
    });
    said.join(" ")
}

/// The notice: it stays until the user presses OK or Stop.
fn notice(label: &Label) -> Notification {
    Notification {
        summary: label.summary.clone(),
        body: body(label.vouched),
        actions: vec![
            ("ok".to_owned(), "OK".to_owned()),
            ("stop".to_owned(), "Stop agent".to_owned()),
        ],
        expires_ms: None,
        replaces: None,
    }
}

/// The host desktop's notice, for when the service can't show one: it has no
/// buttons, so it says how to stop the agent.
fn host_notice(label: &Label, id: SessionId) -> String {
    format!(
        "{}. {} To stop it: hypr-computer stop {}",
        label.summary,
        body(label.vouched),
        id.get()
    )
}

/// "Done", in place of notice `note`: it goes away by itself.
fn done(label: &Label, note: u32) -> Notification {
    Notification {
        summary: format!("AI agent done: {}", label.identity),
        body: label.project.as_deref().map_or_else(
            || "It's no longer working.".to_owned(),
            |project| format!("It's no longer testing {project}."),
        ),
        actions: Vec::new(),
        expires_ms: Some(DONE_MS),
        replaces: Some(note),
    }
}

/// Takeover request notification: stays until the user clicks Take over or
/// Cancel, takes over via view/CLI, stops, or the request times out.
fn takeover_notice(label: &str, reason: &str) -> Notification {
    Notification {
        summary: format!("Agent needs your help: {reason}"),
        body: format!(
            "{label} is waiting for you to take over. Press Escape twice or run \
             `hypr-computer give` when done."
        ),
        actions: vec![
            ("take_over".to_owned(), "Take over".to_owned()),
            ("cancel".to_owned(), "Cancel".to_owned()),
        ],
        expires_ms: None,
        replaces: None,
    }
}

/// Host desktop fallback for a takeover request when no notification service answers.
fn host_takeover_notice(label: &str, reason: &str, id: SessionId) -> String {
    format!(
        "Agent needs your help: {reason} ({label}). Run `hypr-computer watch` or \
         `hypr-computer take {}` to take over.",
        id.get()
    )
}

/// Short-lived replacement for a takeover notice once the request is no longer pending.
fn takeover_done(title: &str, label: &str, note: u32) -> Notification {
    Notification {
        summary: format!("{title}: {label}"),
        body: String::new(),
        actions: Vec::new(),
        expires_ms: Some(DONE_MS),
        replaces: Some(note),
    }
}
